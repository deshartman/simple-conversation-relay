//! `SignatureValidator` over the kit's `signature::Validator` (the algorithm, URL candidates and constant-time compare
//! live in the kit; which URL to rebuild and which headers to trust is the server's policy, in `http::guards`).
use crate::twilio::SignatureValidator;
use conversation_relay_kit::signature::Validator;

pub struct KitSignature {
    validator: Validator,
}

impl KitSignature {
    pub fn new(auth_token: &str) -> Self {
        Self { validator: Validator::new(auth_token) }
    }
}

impl SignatureValidator for KitSignature {
    fn validate_webhook(&self, url: &str, params: &[(String, String)], signature: &str, settings: Option<&str>) -> bool {
        self.validator.validate(url, params, signature, settings)
    }

    fn validate_ws(&self, url: &str, signature: &str) -> bool {
        self.validator.validate_ws_upgrade(url, signature)
    }
}

/// `TWILIO_VALIDATE_WEBHOOKS=false`: every signature is accepted (the guards also skip the header checks).
pub struct AllowAll;

impl SignatureValidator for AllowAll {
    fn validate_webhook(&self, _: &str, _: &[(String, String)], _: &str, _: Option<&str>) -> bool {
        true
    }
    fn validate_ws(&self, _: &str, _: &str) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_garbage_and_accepts_the_twilio_documented_example() {
        let v = KitSignature::new("12345");
        let params: Vec<(String, String)> = [
            ("CallSid", "CA1234567890ABCDE"),
            ("Caller", "+12349013030"),
            ("Digits", "1234"),
            ("From", "+12349013030"),
            ("To", "+18005551212"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let url = "https://mycompany.com/myapp.php?foo=1&bar=2";
        assert!(v.validate_webhook(url, &params, "0/KCTR6DLpKmkAf8muzZqo1nDgQ=", None));
        assert!(!v.validate_webhook(url, &params, "not-a-signature", None));
        assert!(!v.validate_ws("wss://x.example/conversation-relay", ""));
    }
}
