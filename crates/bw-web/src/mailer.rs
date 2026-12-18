//! Async SMTP email sender built on `lettre` (clean no-op when `smtp.enabled == false`).

use lettre::message::{Mailbox, header::ContentType};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use thiserror::Error;

use crate::config::SmtpConfig;

#[derive(Debug, Error)]
pub enum MailError {
    #[error("invalid email address: {0}")]
    InvalidAddress(String),
    #[error("email build failed: {0}")]
    Build(String),
    #[error("SMTP transport failed: {0}")]
    Transport(String),
}

#[derive(Debug, Clone)]
pub struct SmtpMailer {
    cfg: SmtpConfig,
}

impl SmtpMailer {
    #[must_use]
    pub fn new(cfg: SmtpConfig) -> Self {
        Self { cfg }
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.cfg.enabled && !self.cfg.host.trim().is_empty()
    }

    pub async fn send_plain_email(
        &self,
        to_email: &str,
        subject: &str,
        body_text: &str,
    ) -> Result<(), MailError> {
        if !self.is_enabled() {
            tracing::debug!(to = %to_email, subject = %subject, "SMTP disabled; skipping outbound email");
            return Ok(());
        }

        let from_mbox: Mailbox = format!("{} <{}>", self.cfg.from_name, self.cfg.from_address)
            .parse()
            .map_err(|e| MailError::InvalidAddress(format!("{e}")))?;
        let to_mbox: Mailbox = to_email
            .parse()
            .map_err(|e| MailError::InvalidAddress(format!("{e}")))?;

        let email = Message::builder()
            .from(from_mbox)
            .to(to_mbox)
            .subject(subject)
            .header(ContentType::TEXT_PLAIN)
            .body(body_text.to_string())
            .map_err(|e| MailError::Build(e.to_string()))?;

        let mut builder = if self.cfg.allow_insecure_plaintext {
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(self.cfg.host.trim())
                .port(self.cfg.port)
        } else {
            AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(self.cfg.host.trim())
                .map_err(|e| MailError::Transport(e.to_string()))?
                .port(self.cfg.port)
        };

        if !self.cfg.username.trim().is_empty() {
            builder = builder.credentials(Credentials::new(
                self.cfg.username.clone(),
                self.cfg.password.clone(),
            ));
        }

        let mailer = builder.build();
        mailer
            .send(email)
            .await
            .map_err(|e| MailError::Transport(e.to_string()))?;
        Ok(())
    }
}
