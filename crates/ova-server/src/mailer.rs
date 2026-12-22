//! Email delivery abstraction.
//!
//! The account flows need to send a verification token; how it is delivered is
//! pluggable. Production will use an SMTP [`Mailer`] (`lettre`, §1.1); in
//! development and tests the [`DevMailer`] logs the token and records it so a
//! test can complete the verification flow without a mail server.

use std::sync::{Arc, Mutex};

/// Something that can deliver account emails.
pub trait Mailer: Send + Sync + std::fmt::Debug {
    /// Deliver an email-verification token to `email`.
    fn send_verification(&self, email: &str, token: &str);
}

/// A development/test mailer: logs tokens and keeps them for inspection.
#[derive(Debug, Default, Clone)]
pub struct DevMailer {
    sent: Arc<Mutex<Vec<(String, String)>>>,
}

impl DevMailer {
    /// A fresh dev mailer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The most recent verification token issued for `email`, if any.
    #[must_use]
    pub fn last_token_for(&self, email: &str) -> Option<String> {
        self.sent
            .lock()
            .expect("mailer poisoned")
            .iter()
            .rev()
            .find(|(e, _)| e == email)
            .map(|(_, t)| t.clone())
    }
}

impl Mailer for DevMailer {
    fn send_verification(&self, email: &str, token: &str) {
        tracing::info!(target: "ova::mail", email, "DEV email verification token: {token}");
        self.sent
            .lock()
            .expect("mailer poisoned")
            .push((email.to_string(), token.to_string()));
    }
}
