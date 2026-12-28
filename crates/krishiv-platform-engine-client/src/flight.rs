// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The agent data tools' client of a member's engine: one read-only Flight SQL query per call, with a program
//! certificate, naming the person, the agent and the agent's token (AM-T4b). No session cookie is kept, so the
//! engine releases each query's session by itself.
//!
//! Every answer must confirm [`READ_ONLY`]; nothing is fetched before the first one has. A query is planned by
//! `GetFlightInfo` and runs at `DoGet`, so an engine that ignores the header has run nothing when it is refused.

use http::uri::PathAndQuery;
use prost::Message as _;
use tonic::client::Grpc;
use tonic::metadata::{MetadataMap, MetadataValue};
use tonic::transport::Channel;

use crate::client::{
    APPLIED, CallError, MAX_RESPONSE, READ_ONLY, SessionMode, TlsMaterial, encoded, endpoint,
    no_value,
};
use crate::codec::ProstCodec;
use crate::proto::{Any, CommandStatementQuery, FlightData, FlightDescriptor, FlightInfo, Ticket};

/// The agent's client id, which the engine records beside the person it acts for.
pub const ACT_AS_ACTOR: &str = "x-krishiv-act-as-actor";
/// The id of the token the agent presented.
pub const TOKEN_ID: &str = "x-krishiv-token-id";

const COMMAND_TYPE_URL: &str =
    "type.googleapis.com/arrow.flight.protocol.sql.CommandStatementQuery";
const GET_FLIGHT_INFO: &str = "/arrow.flight.protocol.FlightService/GetFlightInfo";
const DO_GET: &str = "/arrow.flight.protocol.FlightService/DoGet";
/// `FlightDescriptor.DescriptorType.CMD`.
const CMD: i32 = 2;
/// The IPC stream format's marker before each message's length.
const CONTINUATION: [u8; 4] = [0xFF; 4];

/// Why [`QueryClient::query`] returned no result.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum QueryError {
    /// The call failed, as any other call to the engine does.
    #[error(transparent)]
    Call(#[from] CallError),
    /// The result passed the size its caller allows.
    #[error("the result is larger than the limit")]
    TooLarge,
}

/// A query's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    /// One Arrow IPC stream.
    pub ipc: Vec<u8>,
    /// The read stopped at the byte limit: the stream holds the batches before it, and the statement is ended.
    pub cut: bool,
}

/// Whom a query is for. The engine refuses a call that names only some of the three.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Named<'a> {
    /// The person the agent acts for.
    pub user_id: &'a str,
    /// The agent's client id.
    pub actor: &'a str,
    /// The id of its token.
    pub token_id: &'a str,
}

impl Named<'_> {
    fn request<T>(&self, message: T) -> Result<tonic::Request<T>, CallError> {
        let mut request = tonic::Request::new(message);
        let headers = [
            (crate::client::ACT_AS_USER, encoded(self.user_id)),
            (ACT_AS_ACTOR, encoded(self.actor)),
            (TOKEN_ID, encoded(self.token_id)),
            (READ_ONLY, "true".to_owned()),
        ];
        for (name, value) in headers {
            let value = MetadataValue::try_from(value)
                .map_err(|e| CallError::NoAnswer(no_value(name, &e)))?;
            request.metadata_mut().insert(name, value);
        }
        Ok(request)
    }
}

/// One member's Flight SQL client. Cloning shares the channel.
#[derive(Debug, Clone)]
pub struct QueryClient {
    channel: Channel,
}

impl QueryClient {
    /// A client of the member at `address`; it connects at the first call.
    ///
    /// # Errors
    /// [`CallError::NoAnswer`] when the address or the TLS material cannot be used.
    pub fn connect_lazy(address: &str, tls: Option<&TlsMaterial>) -> Result<Self, CallError> {
        Ok(Self {
            channel: endpoint(address, tls)?.connect_lazy(),
        })
    }

    async fn grpc(&self) -> Result<Grpc<Channel>, CallError> {
        let mut grpc = Grpc::new(self.channel.clone())
            .max_decoding_message_size(MAX_RESPONSE)
            .max_encoding_message_size(MAX_RESPONSE);
        grpc.ready()
            .await
            .map_err(|e| CallError::NoAnswer(no_value("connect", &e)))?;
        Ok(grpc)
    }

    /// Runs one statement and returns its result as an Arrow IPC stream of at most `max_bytes` (its end marker
    /// aside), cut at a batch's edge when the result is larger. Bounded in time by the caller, which cancels it by
    /// dropping the future.
    ///
    /// # Errors
    /// [`QueryError::Call`] for the engine's refusal, no answer or an answer that does not confirm a read-only
    /// session; [`QueryError::TooLarge`] when the schema alone passes `max_bytes`.
    pub async fn query(
        &self,
        who: Named<'_>,
        sql: &str,
        max_bytes: usize,
    ) -> Result<Fetched, QueryError> {
        let command = Any {
            type_url: COMMAND_TYPE_URL.to_owned(),
            value: CommandStatementQuery {
                query: sql.to_owned(),
            }
            .encode_to_vec(),
        };
        let descriptor = FlightDescriptor {
            r#type: CMD,
            cmd: command.encode_to_vec(),
        };
        let info = confirmed(
            self.grpc()
                .await?
                .unary(
                    who.request(descriptor)?,
                    PathAndQuery::from_static(GET_FLIGHT_INFO),
                    ProstCodec::<FlightDescriptor, FlightInfo>::default(),
                )
                .await,
        )?;

        let mut out = Vec::new();
        let mut schema = false;
        let mut cut = false;
        'read: for ticket in info.endpoint.into_iter().filter_map(|e| e.ticket) {
            let mut stream = confirmed(
                self.grpc()
                    .await?
                    .server_streaming(
                        who.request(ticket)?,
                        PathAndQuery::from_static(DO_GET),
                        ProstCodec::<Ticket, FlightData>::default(),
                    )
                    .await,
            )?;
            // Each endpoint's stream starts with the schema; one IPC stream has it once.
            let mut first = true;
            while let Some(data) = stream.message().await.map_err(CallError::from)? {
                let skip = first && schema;
                first = false;
                if !skip {
                    match append(&mut out, &data, max_bytes) {
                        Ok(()) => schema = true,
                        Err(QueryError::TooLarge) if schema => {
                            cut = true;
                            break 'read;
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
        }
        if !schema {
            return Err(CallError::NoAnswer(no_value("result", &"no schema")).into());
        }
        out.extend_from_slice(&CONTINUATION);
        out.extend_from_slice(&0_u32.to_le_bytes());
        Ok(Fetched { ipc: out, cut })
    }
}

/// The answer, once it confirms the session only reads. A refusal of the caller itself comes before any session.
fn confirmed<T>(answer: Result<tonic::Response<T>, tonic::Status>) -> Result<T, CallError> {
    let applied = |metadata: &MetadataMap| {
        let mut values = metadata.get_all(READ_ONLY).iter();
        values.next().is_some_and(|v| v == APPLIED) && values.next().is_none()
    };
    match answer {
        Ok(answer) if applied(answer.metadata()) => Ok(answer.into_inner()),
        Ok(_) => Err(CallError::NotConfirmed(SessionMode::Read)),
        Err(status) => {
            let applied = applied(status.metadata());
            Err(match CallError::from(status) {
                CallError::Engine(e) if !applied && !e.refuses_caller() => {
                    CallError::NotConfirmed(SessionMode::Read)
                }
                e => e,
            })
        }
    }
}

/// Appends `data` as one message of the IPC stream format: the marker, the header's length padded to 8, the header,
/// the body. A `FlightData` without a header (metadata only) adds nothing.
fn append(out: &mut Vec<u8>, data: &FlightData, max_bytes: usize) -> Result<(), QueryError> {
    if data.data_header.is_empty() {
        return Ok(());
    }
    let padded = data.data_header.len().next_multiple_of(8);
    let size = 8 + padded + data.data_body.len();
    if out.len().saturating_add(size) > max_bytes {
        return Err(QueryError::TooLarge);
    }
    let length = u32::try_from(padded).map_err(|_| QueryError::TooLarge)?;
    out.reserve(size);
    out.extend_from_slice(&CONTINUATION);
    out.extend_from_slice(&length.to_le_bytes());
    out.extend_from_slice(&data.data_header);
    out.resize(out.len() + padded - data.data_header.len(), 0);
    out.extend_from_slice(&data.data_body);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{FlightData, QueryError, append};

    #[test]
    fn a_message_is_framed_with_its_padded_length_and_bounded() -> Result<(), QueryError> {
        let data = FlightData {
            data_header: vec![7; 5],
            data_body: vec![9; 8],
        };
        let mut out = Vec::new();
        append(&mut out, &data, 24)?;
        assert_eq!(out[..8], [0xFF, 0xFF, 0xFF, 0xFF, 8, 0, 0, 0]);
        assert_eq!(out[8..16], [7, 7, 7, 7, 7, 0, 0, 0]);
        assert_eq!(out[16..], [9; 8]);
        assert_eq!(append(&mut out, &data, 47), Err(QueryError::TooLarge));
        Ok(())
    }
}
