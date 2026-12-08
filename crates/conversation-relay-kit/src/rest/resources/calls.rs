use serde::Deserialize;

use crate::rest::Client;
use crate::rest::endpoint::{Endpoint, Method, Response};
use crate::rest::error::Error;
use crate::rest::form::{Form, FormValue};

/// The call resource, as far as this crate models it. Everything else is in
/// [`Response::raw`](crate::rest::Response::raw).
#[derive(Clone, Debug, Deserialize)]
#[non_exhaustive]
pub struct Call {
    /// The call SID (`CA...`).
    pub sid: String,
    /// The call status (`queued`, ...).
    #[serde(default)]
    pub status: Option<String>,
}

/// An HTTP method for a callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HttpMethod {
    /// `GET`
    Get,
    /// `POST`
    Post,
}

impl HttpMethod {
    fn as_str(self) -> &'static str {
        match self {
            HttpMethod::Get => "GET",
            HttpMethod::Post => "POST",
        }
    }
}

/// Parameters for creating a call. Fields are sent in twilio-node's order (`To`, `From`,
/// `StatusCallback`, `StatusCallbackEvent`..., `StatusCallbackMethod`, `Record`, `Url`,
/// `Twiml`), then the [`extra`](CreateCall::extra) fields in call order.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CreateCall {
    to: String,
    from: String,
    twiml: Option<String>,
    url: Option<String>,
    record: Option<bool>,
    status_callback: Option<String>,
    status_callback_method: Option<HttpMethod>,
    status_callback_event: Vec<String>,
    extra: Vec<(String, String)>,
}

impl CreateCall {
    /// A call from `from` to `to`. Add `twiml` or `url`.
    pub fn new(to: impl Into<String>, from: impl Into<String>) -> Self {
        CreateCall {
            to: to.into(),
            from: from.into(),
            twiml: None,
            url: None,
            record: None,
            status_callback: None,
            status_callback_method: None,
            status_callback_event: Vec::new(),
            extra: Vec::new(),
        }
    }

    /// Inline TwiML, for example `VoiceResponse::to_xml()` output.
    #[must_use]
    pub fn twiml(mut self, twiml: impl Into<String>) -> Self {
        self.twiml = Some(twiml.into());
        self
    }

    /// A URL that returns TwiML.
    #[must_use]
    pub fn url(mut self, url: impl Into<String>) -> Self {
        self.url = Some(url.into());
        self
    }

    /// Record the call.
    #[must_use]
    pub fn record(mut self, record: bool) -> Self {
        self.record = Some(record);
        self
    }

    /// Where Twilio posts call status changes.
    #[must_use]
    pub fn status_callback(mut self, url: impl Into<String>) -> Self {
        self.status_callback = Some(url.into());
        self
    }

    /// The HTTP method for the status callback.
    #[must_use]
    pub fn status_callback_method(mut self, method: HttpMethod) -> Self {
        self.status_callback_method = Some(method);
        self
    }

    /// The status events to post (`initiated`, `ringing`, `answered`, `completed`); sent as
    /// repeated `StatusCallbackEvent` fields.
    #[must_use]
    pub fn status_callback_event<I, S>(mut self, events: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.status_callback_event = events.into_iter().map(Into::into).collect();
        self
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

impl Endpoint for CreateCall {
    type Output = Call;

    fn method(&self) -> Method {
        Method::POST
    }

    fn path(&self, account_sid: &str) -> String {
        format!("/2010-04-01/Accounts/{account_sid}/Calls.json")
    }

    fn form(&self) -> Form {
        let mut f = Form::new();
        f.push("To", &self.to);
        f.push("From", &self.from);
        f.push("StatusCallback", &self.status_callback);
        f.push("StatusCallbackEvent", &self.status_callback_event);
        f.push(
            "StatusCallbackMethod",
            self.status_callback_method.map(HttpMethod::as_str),
        );
        f.push("Record", self.record);
        f.push("Url", &self.url);
        f.push("Twiml", &self.twiml);
        for (k, v) in &self.extra {
            f.push(k, v);
        }
        f
    }
}

/// `client.calls()`.
#[derive(Clone, Copy, Debug)]
pub struct Calls<'a> {
    pub(crate) client: &'a Client,
}

impl Calls<'_> {
    /// Create (place) a call.
    pub async fn create(&self, call: CreateCall) -> Result<Response<Call>, Error> {
        self.client.execute(&call).await
    }
}
