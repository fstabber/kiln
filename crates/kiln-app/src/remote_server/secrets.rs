//! Answer the secrets an agent on the server asks for, without them entering the thread.

use super::{button, card, card_title, hint, input, primary, Client, RemoteServer};
use gpui::{div, prelude::*, Context};
use kiln_core::remote::{Scope, SecretAnswer, SecretRequest, ThreadDetail};

impl RemoteServer {
    /// Forget what was typed once the request it was for is gone.
    pub(super) fn sync_secrets(&mut self, cx: &mut Context<Self>) {
        let waiting = self
            .live
            .as_ref()
            .and_then(|live| live.detail.as_ref())
            .and_then(|detail| detail.secrets.first())
            .map(|request| request.name.clone());
        if self.secret_for != waiting {
            self.secret_for = waiting;
            self.secret_value.update(cx, |input, cx| input.clear(cx));
            self.secret_reference
                .update(cx, |input, cx| input.clear(cx));
        }
    }

    pub(super) fn answer_secret(&mut self, answer: Option<SecretAnswer>, cx: &mut Context<Self>) {
        if !self.connected || self.busy || !self.can(Scope::SecretsWrite) {
            return;
        }
        let Some(detail) = self.live.as_ref().and_then(|live| live.detail.as_ref()) else {
            return;
        };
        let Some(name) = detail.secrets.first().map(|request| request.name.clone()) else {
            return;
        };
        let thread = detail.thread.id;
        let answer = match answer {
            Some(answer) => answer,
            None => {
                let value = self.secret_value.read(cx).text().to_owned();
                let reference = self.secret_reference.read(cx).text().trim().to_owned();
                match (value.is_empty(), reference.is_empty()) {
                    (false, _) => SecretAnswer::Value { value },
                    (true, false) => SecretAnswer::Reference { reference },
                    (true, true) => return,
                }
            }
        };
        let Some(client) = self
            .saved
            .as_ref()
            .and_then(|saved| Client::from_saved(saved).ok())
        else {
            return;
        };
        self.busy = true;
        self.action_notice = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = blocking::unblock(move || {
                client.post::<()>(&format!("threads/{thread}/secrets/{name}"), &answer)
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(()) => {
                        this.secret_value.update(cx, |input, cx| input.clear(cx));
                        this.secret_reference
                            .update(cx, |input, cx| input.clear(cx));
                    }
                    Err(error) => this.action_notice = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn secret_cards(
        &self,
        detail: &ThreadDetail,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div().flex().flex_col().flex_shrink_0().children(
            detail
                .secrets
                .iter()
                .enumerate()
                .map(|(index, request)| self.secret_card(index, request, cx)),
        )
    }

    fn secret_card(
        &self,
        index: usize,
        request: &SecretRequest,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = self.theme;
        let card = card(theme, theme.warn)
            .child(card_title(
                theme.warn,
                format!("The agent asks for {}", request.name),
            ))
            .child(request.reason.clone());
        if !self.can(Scope::SecretsWrite) {
            return card.child(hint(
                theme,
                "This device may not supply secrets. Another device can answer.",
            ));
        }
        // One request is answered at a time, in the order the agent asked.
        if index > 0 {
            return card.child(hint(theme, "Waiting for the request above."));
        }
        let writable = self.connected && !self.busy;
        card.child(hint(
            theme,
            "The value goes to a private file on the server and never into the thread.",
        ))
        .child(input(theme, self.secret_value.clone()))
        .when(!request.references.is_empty(), |card| {
            card.child(hint(
                theme,
                format!(
                    "Or a 1Password reference the server allows: {}",
                    request.references.join(", ")
                ),
            ))
            .child(input(theme, self.secret_reference.clone()))
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_1p5()
                .child(
                    button(theme, "secret-decline", "Decline", writable).on_click(cx.listener(
                        |this, _, _, cx| this.answer_secret(Some(SecretAnswer::Decline), cx),
                    )),
                )
                .child(
                    primary(theme, "secret-save", "Give privately", writable)
                        .on_click(cx.listener(|this, _, _, cx| this.answer_secret(None, cx))),
                ),
        )
    }
}
