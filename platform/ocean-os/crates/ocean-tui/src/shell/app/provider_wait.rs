//! What a person can do about a chat that waits for a provider: cancel it, let it go
//! on now, or let it go on with another model.

use ocean_core::RequestId;
use reqwest::Method;
use serde_json::{json, Value};

use super::{Action, App};
use crate::shell::{
    client::DaemonClient,
    running::{NoList, RunningList},
};

#[derive(Debug, Clone)]
pub enum WaitAction {
    Cancel,
    /// Go on now, with this model or the one that was refused.
    Start(Option<String>),
    /// What the person reads once the daemon has answered.
    Answered(String),
}

impl App {
    /// The daemon's list is right, also about a chat that was opened later.
    pub(super) fn see_wait(&mut self, answer: &Result<RunningList, NoList>) {
        let Ok(list) = answer else {
            return;
        };
        let mut waits = list.running.iter();
        let own = waits.find(|turn| turn.chat == self.session_id && turn.waiting.is_some());
        let wait = own.and_then(|turn| turn.waiting.clone());
        self.chat
            .set_provider_wait(wait.filter(|_| self.session_id.is_some()));
    }

    pub(super) fn wait_action(&mut self, action: &WaitAction) {
        let start = match action {
            WaitAction::Answered(notice) => return self.set_notice(notice.clone()),
            WaitAction::Cancel => None,
            WaitAction::Start(model) => Some(model.clone()),
        };
        let Some(message) = self.chat.waits_for().map(|wait| wait.message) else {
            return self.set_notice("this chat waits for nothing".into());
        };
        let cancelled = match self.flow.helpers_of(self.session_id).is_empty() {
            true => "cancelled · the finished work stays in the chat",
            false => "cancelled · its helpers go on, and /stop stops them",
        };
        let (client, tx) = (self.client.clone(), self.actions_tx.clone());
        tokio::spawn(async move {
            let answer = match start {
                Some(model) => client.start_waiting(message, model).await,
                None => client
                    .cancel_request(message)
                    .await
                    .map(|_| cancelled.into()),
            };
            let notice = answer.unwrap_or_else(|error| format!("that did not work · {error}"));
            let _ = tx.send(Action::ProviderWait(WaitAction::Answered(notice)));
        });
    }
}

impl DaemonClient {
    async fn start_waiting(
        &self,
        message: RequestId,
        model: Option<String>,
    ) -> Result<String, String> {
        let path = format!("/v1/requests/{message}/start");
        let request = self.request(Method::POST, &path);
        let body = json!({ "model_id": model });
        let answer = request.json(&body).send().await;
        let answer = answer.map_err(|_| "the daemon does not answer".to_owned())?;
        let started = answer.status().is_success();
        let answer: Value = answer.json().await.unwrap_or_default();
        if started {
            return Ok("goes on now".into());
        }
        Err(match answer["error"].as_str() {
            Some("not_waiting") => "this chat no longer waits".into(),
            Some("model_unavailable") => "that model is not available".into(),
            other => other.unwrap_or("the daemon refused").to_owned(),
        })
    }
}
