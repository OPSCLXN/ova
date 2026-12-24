//! What the operator can do from the command line, even while the server runs:
//! help people who lost access, and back up the database.

use std::path::PathBuf;

use ova_auth::{recovery, SecretKey};

use crate::db::{AuthRow, CodePurpose, Db};
use crate::service::code_tag;
use crate::{now_ms, ServerError};

/// An operator's tools.
#[derive(Debug)]
pub struct Admin {
    db: Db,
    key: SecretKey,
}

impl Admin {
    /// Work on `db`, with the server's master key.
    #[must_use]
    pub fn new(db: Db, key: SecretKey) -> Self {
        Self { db, key }
    }

    async fn account(&self, email: &str) -> Result<AuthRow, ServerError> {
        let email = email.trim().to_lowercase();
        let found = self.db.auth_by_email(email.clone()).await?;
        found.ok_or_else(|| ServerError::Other(format!("aucun compte pour {email}")))
    }

    /// Consider an address verified. Returns the account's handle.
    ///
    /// # Errors
    /// If there is no such account.
    pub async fn verify_email(&self, email: &str) -> Result<String, ServerError> {
        let user = self.account(email).await?.profile;
        self.db.set_email_verified(user.id).await?;
        Ok(user.handle)
    }

    /// Make a code with which the account's owner can choose a new password.
    ///
    /// # Errors
    /// If there is no such account.
    pub async fn reset_code(&self, email: &str) -> Result<String, ServerError> {
        let user = self.account(email).await?.profile.id;
        let code = recovery::short_code();
        let purpose = CodePurpose::ResetPassword;
        let tag = code_tag(&self.key, user, purpose, &code);
        self.db.put_email_code(user, purpose, tag, now_ms()).await?;
        Ok(code)
    }

    /// Turn off an account's second factor. Returns its handle.
    ///
    /// # Errors
    /// If there is no such account, or no second factor on it.
    pub async fn disable_second_factor(&self, email: &str) -> Result<String, ServerError> {
        let row = self.account(email).await?;
        if !row.totp {
            return Err(ServerError::Other(
                "ce compte n'utilise pas la double authentification".into(),
            ));
        }
        self.db.disable_totp(row.profile.id).await?;
        Ok(row.profile.handle)
    }

    /// Copy the database to `to`, consistently, while it is in use.
    ///
    /// # Errors
    /// If `to` exists or cannot be written.
    pub async fn backup(&self, to: PathBuf) -> Result<(), ServerError> {
        if to.exists() {
            return Err(ServerError::Other(format!("{} existe déjà", to.display())));
        }
        Ok(self.db.backup(to).await?)
    }
}
