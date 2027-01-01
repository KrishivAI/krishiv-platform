// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Submitting a statement or a load over Spark Connect.

use super::*;

impl ConnectEngine {
    pub(super) async fn takes_writes_inner(&self, target: &Target) -> Result<bool, NoAnswer> {
        let client = self.client(target)?;
        let writes = self.owned_as(target, SessionMode::Write);
        match client.confirm_mode(writes.ids()).await {
            Ok(()) => Ok(true),
            // An engine without the mode; a member that does not know the writes group refuses the caller.
            Err(CallError::NotConfirmed(_) | CallError::Engine(_)) => Ok(false),
            Err(e @ (CallError::NoAnswer(_) | CallError::OtherSession)) => Err(no_answer(e)),
        }
    }

    /// `kept`: the engine's id of the kept session, and whether to set the submission's position.
    pub(super) async fn submit_inner(
        &self,
        submission: &Submission,
        kept: Option<(&str, bool)>,
    ) -> Result<Submitted, NoAnswer> {
        let target = &submission.target;
        let client = self.client(target)?;
        let mut owned = self.owned(target);
        owned.traceparent = submission.trace.map(|t| t.traceparent_text());
        let observed = kept.map(|(server_id, _)| server_id);
        if kept.is_none_or(|(_, moves)| moves)
            && let Some(position) =
                position(submission.catalog.as_deref(), submission.schema.as_deref())
        {
            let own = owned.with_operation(Uuid::now_v7());
            let answered = match &position {
                Position::Sql(sql) => client.execute_sql(own.observed(observed), sql, false).await,
                Position::Catalog(name) => {
                    client
                        .set_current_catalog(own.observed(observed), name)
                        .await
                }
            };
            let drained = match answered {
                Ok(mut stream) => loop {
                    match stream.message().await {
                        Ok(Some(_)) => {}
                        Err(status) => break Err(CallError::from(status)),
                        Ok(None) => break Ok(()),
                    }
                },
                Err(e) => Err(e),
            };
            match drained {
                Ok(()) => {}
                Err(CallError::Engine(e)) => {
                    let mut failure = Self::failure(&client, own.ids(), e).await;
                    // Its position is in the `USE`, a text the caller never sent.
                    (failure.start, failure.stop) = (None, None);
                    match failure.class.as_str() {
                        "KRISHIV_UNSUPPORTED_FEATURE"
                            if submission.catalog.is_some() && submission.schema.is_some() =>
                        {
                            POSITION_MESSAGE.clone_into(&mut failure.message);
                        }
                        READ_ONLY => {
                            READ_ONLY_POSITION_MESSAGE.clone_into(&mut failure.message);
                        }
                        _ => {}
                    }
                    return Ok(Submitted::Refused(failure));
                }
                Err(CallError::NotConfirmed(_)) => return Ok(not_confirmed()),
                Err(e) => return Err(no_answer(e)),
            }
        }
        let sent = async {
            let (text, parameters) = (&submission.text, &submission.parameters);
            let mut stream = client
                .execute_sql_with(owned.observed(observed), text, parameters, true)
                .await?;
            Ok(stream.message().await.map(|_| ())?)
        };
        self.submitted(target, &client, &owned, sent.await).await
    }

    pub(super) async fn submit_load_inner(
        &self,
        t: &Target,
        load: LoadPlan,
    ) -> Result<Submitted, NoAnswer> {
        let client = self.client(t)?;
        let owned = self.owned(t);
        let sent = async {
            let mut stream = client.execute_load(owned.ids(), load).await?;
            Ok(stream.message().await.map(|_| ())?)
        };
        self.submitted(t, &client, &owned, sent.await).await
    }

    /// What the engine's first message says of a submitted operation.
    async fn submitted(
        &self,
        target: &Target,
        client: &EngineClient,
        owned: &OwnedIds,
        first: Result<(), CallError>,
    ) -> Result<Submitted, NoAnswer> {
        match first {
            Ok(()) => {
                self.keep(target);
                Ok(Submitted::Accepted {
                    engine_handle: None,
                })
            }
            Err(CallError::Engine(e)) if e.is("INVALID_HANDLE.OPERATION_ALREADY_EXISTS") => {
                Ok(Submitted::Known)
            }
            Err(CallError::Engine(e)) if e.is("INVALID_HANDLE.OPERATION_ABANDONED") => {
                Ok(Submitted::Abandoned)
            }
            Err(CallError::Engine(e)) => Ok(Submitted::Refused(
                Self::failure(client, owned.ids(), e).await,
            )),
            Err(CallError::NotConfirmed(_)) => Ok(not_confirmed()),
            Err(e) => Err(no_answer(e)),
        }
    }
}
