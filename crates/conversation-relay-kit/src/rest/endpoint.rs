//! The generic request layer: [`Endpoint`] and [`Response`].

use reqwest::header::HeaderMap;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::form::Form;

pub use reqwest::Method;

/// One API operation. Implement it to call something this crate does not model; the client
/// supplies auth, the host, retries and error handling.
pub trait Endpoint {
    /// What a successful body decodes into.
    type Output: DeserializeOwned;

    /// The HTTP method.
    fn method(&self) -> Method;

    /// The path below the base URL, starting with `/`.
    fn path(&self, account_sid: &str) -> String;

    /// The form fields, in the order they are sent.
    fn form(&self) -> Form;
}

/// A successful reply.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Response<T> {
    /// The decoded body.
    pub data: T,
    /// The whole JSON body, for fields `data` does not model.
    pub raw: Value,
    /// The HTTP status (2xx).
    pub status: u16,
    /// The response headers (for example `Twilio-Request-Id`).
    pub headers: HeaderMap,
}
