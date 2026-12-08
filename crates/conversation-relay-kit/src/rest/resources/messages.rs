use serde::Deserialize;

use crate::rest::Client;
use crate::rest::endpoint::{Endpoint, Method, Response};
use crate::rest::error::Error;
use crate::rest::form::{Form, FormValue};

/// The message resource, as far as this crate models it. Everything else is in
/// [`Response::raw`](crate::rest::Response::raw).
#[derive(Clone, Debug, Deserialize)]
#[non_exhaustive]
pub struct Message {
    /// The message SID (`SM...` or `MM...`).
    pub sid: String,
    /// The message status (`queued`, ...).
    #[serde(default)]
    pub status: Option<String>,
}

/// Parameters for sending a message. Fields are sent as `To`, `From`, `Body`, then the
/// [`extra`](CreateMessage::extra) fields in call order.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CreateMessage {
    to: String,
    from: String,
    body: String,
    extra: Vec<(String, String)>,
}

impl CreateMessage {
    /// A message `body` from `from` to `to`.
    pub fn new(to: impl Into<String>, from: impl Into<String>, body: impl Into<String>) -> Self {
        CreateMessage {
            to: to.into(),
            from: from.into(),
            body: body.into(),
            extra: Vec::new(),
        }
    }

    /// Any other form field, appended after the typed ones. A list value repeats the key.
    #[must_use]
    pub fn extra(mut self, name: impl Into<String>, value: impl FormValue) -> Self {
        let name = name.into();
        let mut pairs = Vec::new();
        value.append_to(&name, &mut pairs);
        self.extra.extend(pairs);
        self
    }
}

impl Endpoint for CreateMessage {
    type Output = Message;

    fn method(&self) -> Method {
        Method::POST
    }

    fn path(&self, account_sid: &str) -> String {
        format!("/2010-04-01/Accounts/{account_sid}/Messages.json")
    }

    fn form(&self) -> Form {
        let mut f = Form::new();
        f.push("To", &self.to);
        f.push("From", &self.from);
        f.push("Body", &self.body);
        for (k, v) in &self.extra {
            f.push(k, v);
        }
        f
    }
}

/// `client.messages()`.
#[derive(Clone, Copy, Debug)]
pub struct Messages<'a> {
    pub(crate) client: &'a Client,
}

impl Messages<'_> {
    /// Send a message.
    pub async fn create(&self, message: CreateMessage) -> Result<Response<Message>, Error> {
        self.client.execute(&message).await
    }
}
