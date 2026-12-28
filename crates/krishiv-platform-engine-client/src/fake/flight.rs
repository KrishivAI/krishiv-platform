// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An in-process Flight SQL server for [`crate::flight`]'s tests: it records what it was sent and answers one ticket
//! with [`State::messages`]. A statement starting `SELEX` is refused (`PARSE_SYNTAX_ERROR`).

use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};

use prost::Message as _;
use tokio_stream::StreamExt as _;
use tonic::body::Body;
use tonic::metadata::MetadataMap;
use tonic::server::{Grpc, NamedService, ServerStreamingService, UnaryService};
use tonic::{Request, Response, Status};

use crate::client::{APPLIED, READ_ONLY};
use crate::codec::ProstCodec;
use crate::proto::{
    Any, CommandStatementQuery, FlightData, FlightDescriptor, FlightEndpoint, FlightInfo, Ticket,
};

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type Messages = Pin<Box<dyn tokio_stream::Stream<Item = Result<FlightData, Status>> + Send>>;

/// What the fake holds and what it was sent.
#[derive(Debug, Default)]
pub struct State {
    /// What `DoGet` streams.
    pub messages: Vec<FlightData>,
    /// `DoGet` never ends after its messages.
    pub stalls: bool,
    /// The statement of every `GetFlightInfo`, in order.
    pub statements: Vec<String>,
    /// The method and the headers of every call, in order.
    pub calls: Vec<(String, MetadataMap)>,
    /// Answer without `x-krishiv-read-only: applied`, as an engine that ignores the header.
    pub no_read_only: bool,
}

/// The fake engine; clones share its state.
#[derive(Debug, Clone, Default)]
pub struct FlightFake(Arc<Mutex<State>>);

impl FlightFake {
    /// Its state.
    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct InfoSvc(FlightFake);

impl UnaryService<FlightDescriptor> for InfoSvc {
    type Response = FlightInfo;
    type Future = BoxFuture<Result<Response<FlightInfo>, Status>>;

    fn call(&mut self, request: Request<FlightDescriptor>) -> Self::Future {
        let answer = Any::decode(request.into_inner().cmd.as_slice())
            .and_then(|any| CommandStatementQuery::decode(any.value.as_slice()))
            .map_err(|e| Status::invalid_argument(e.to_string()))
            .and_then(|command| {
                let refused = command.query.starts_with("SELEX");
                self.0.lock().statements.push(command.query);
                if refused {
                    return Err(super::engine_error(
                        "PARSE_SYNTAX_ERROR",
                        "42601",
                        "syntax error",
                    ));
                }
                Ok(Response::new(FlightInfo {
                    endpoint: vec![FlightEndpoint {
                        ticket: Some(Ticket {
                            ticket: b"t".to_vec(),
                        }),
                    }],
                }))
            });
        Box::pin(async move { answer })
    }
}

struct GetSvc(FlightFake);

impl ServerStreamingService<Ticket> for GetSvc {
    type Response = FlightData;
    type ResponseStream = Messages;
    type Future = BoxFuture<Result<Response<Messages>, Status>>;

    fn call(&mut self, _request: Request<Ticket>) -> Self::Future {
        let (messages, stalls) = {
            let state = self.0.lock();
            (state.messages.clone(), state.stalls)
        };
        let messages = tokio_stream::iter(messages.into_iter().map(Ok));
        let stream: Messages = if stalls {
            Box::pin(messages.chain(tokio_stream::pending()))
        } else {
            Box::pin(messages)
        };
        Box::pin(async move { Ok(Response::new(stream)) })
    }
}

impl NamedService for FlightFake {
    const NAME: &'static str = "arrow.flight.protocol.FlightService";
}

impl tower_service::Service<http::Request<Body>> for FlightFake {
    type Response = http::Response<Body>;
    type Error = Infallible;
    type Future = BoxFuture<Result<http::Response<Body>, Infallible>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: http::Request<Body>) -> Self::Future {
        let fake = self.clone();
        Box::pin(async move {
            let method = req
                .uri()
                .path()
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_owned();
            let applied = {
                let mut state = fake.lock();
                let headers = MetadataMap::from_headers(req.headers().clone());
                state.calls.push((method.clone(), headers));
                !state.no_read_only
            };
            let mut answer = match method.as_str() {
                "GetFlightInfo" => {
                    Grpc::new(ProstCodec::default())
                        .unary(InfoSvc(fake), req)
                        .await
                }
                "DoGet" => {
                    Grpc::new(ProstCodec::default())
                        .server_streaming(GetSvc(fake), req)
                        .await
                }
                _ => Status::unimplemented(method).into_http(),
            };
            if applied {
                answer
                    .headers_mut()
                    .insert(READ_ONLY, http::HeaderValue::from_static(APPLIED));
            }
            Ok(answer)
        })
    }
}

/// Serves a fresh fake on a loopback port; the server runs until the runtime ends.
///
/// # Errors
/// The port could not be bound.
pub async fn serve() -> std::io::Result<(FlightFake, SocketAddr)> {
    let fake = FlightFake::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let service = fake.clone();
    tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(service)
            .serve_with_incoming(tokio_stream::wrappers::TcpListenerStream::new(listener))
            .await
    });
    Ok((fake, address))
}
