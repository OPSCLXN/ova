//! Account e-mails: verification and password-reset codes, security notices.
//!
//! [`Mailer`] is what the service needs; [`SmtpMailer`] delivers through any
//! standard mail provider, [`LogMailer`] writes the message to the server's log
//! for an operator without one, and keeps copies for tests.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use lettre::message::{header::ContentType, Mailbox};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use tokio::sync::mpsc;

/// Mails waiting to be sent before new ones are refused.
const QUEUE: usize = 256;

/// Pauses before each new attempt.
const RETRIES: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(60),
    Duration::from_secs(300),
];

/// How long one delivery attempt may take.
const TIMEOUT: Duration = Duration::from_secs(20);

/// What a mail is about.
#[derive(Clone, PartialEq, Eq)]
pub enum MailKind {
    /// Prove this address, for this account, with this code. Naming the account
    /// lets the owner of the address notice one they did not create.
    VerifyEmail {
        /// The account's handle.
        handle: String,
        /// The code.
        code: String,
    },
    /// Choose a new password for this account with this code.
    ResetPassword {
        /// The account's handle.
        handle: String,
        /// The code.
        code: String,
    },
    /// Someone tried to create a second account with this address.
    AlreadyRegistered,
    /// The password was just changed.
    PasswordChanged,
    /// The operator is checking the configuration.
    Test,
}

/// A mail to send.
#[derive(Clone, PartialEq, Eq)]
pub struct Mail {
    /// The recipient's address.
    pub to: String,
    /// What to tell them.
    pub kind: MailKind,
}

// Neither addresses nor codes belong in a log.
impl std::fmt::Debug for MailKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            MailKind::VerifyEmail { .. } => "VerifyEmail",
            MailKind::ResetPassword { .. } => "ResetPassword",
            MailKind::AlreadyRegistered => "AlreadyRegistered",
            MailKind::PasswordChanged => "PasswordChanged",
            MailKind::Test => "Test",
        })
    }
}

impl std::fmt::Debug for Mail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mail")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl Mail {
    /// The subject and text, in French.
    #[must_use]
    pub fn compose(&self, server: &str) -> (String, String) {
        let ignore =
            "Si vous n'êtes pas à l'origine de cette demande, ignorez simplement ce message.";
        let (subject, text) = match &self.kind {
            MailKind::VerifyEmail { handle, code } => (
                format!("{code} est votre code de vérification"),
                format!(
                    "Bienvenue sur {server} !\n\n\
                     Pour activer le compte @{handle}, saisissez ce code dans Ova :\n\n    \
                     {code}\n\nIl est valable 30 minutes.\n\n{ignore}"
                ),
            ),
            MailKind::ResetPassword { handle, code } => (
                format!("{code} est votre code de réinitialisation"),
                format!(
                    "Pour choisir un nouveau mot de passe pour le compte @{handle} sur {server}, \
                     saisissez ce code dans Ova :\n\n    {code}\n\nIl est valable 30 minutes. Ne le communiquez à \
                     personne : l'équipe de {server} ne vous le demandera jamais.\n\n{ignore}"
                ),
            ),
            MailKind::AlreadyRegistered => (
                "Vous avez déjà un compte".to_string(),
                format!(
                    "Quelqu'un vient d'essayer de créer un compte sur {server} avec votre \
                     adresse, mais vous en avez déjà un.\n\n\
                     Si c'était vous, connectez-vous simplement, ou utilisez « mot de passe \
                     oublié » dans Ova.\n\n{ignore}"
                ),
            ),
            MailKind::PasswordChanged => (
                "Votre mot de passe a été modifié".to_string(),
                format!(
                    "Le mot de passe de votre compte sur {server} vient d'être modifié, et vos \
                     autres appareils ont été déconnectés.\n\n\
                     Si ce n'était pas vous, utilisez immédiatement « mot de passe oublié » dans \
                     Ova pour reprendre le contrôle de votre compte."
                ),
            ),
            MailKind::Test => (
                "Test d'envoi réussi".to_string(),
                format!("L'envoi d'e-mails de {server} fonctionne."),
            ),
        };
        (format!("{server} — {subject}"), format!("{text}\n"))
    }
}

/// Something that can deliver account mails. Never blocks: delivery happens in
/// the background.
pub trait Mailer: Send + Sync + std::fmt::Debug {
    /// Send a mail.
    fn send(&self, mail: Mail);

    /// Whether mails really reach their recipient.
    fn delivers(&self) -> bool;
}

/// Writes mails to the server's log, where the operator can read the codes, and
/// remembers them.
#[derive(Debug, Default, Clone)]
pub struct LogMailer {
    sent: Arc<Mutex<Vec<Mail>>>,
}

impl LogMailer {
    /// How many mails to remember.
    const KEEP: usize = 100;

    /// A mailer that has sent nothing yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Mails sent to `address`, oldest first.
    #[must_use]
    pub fn sent_to(&self, address: &str) -> Vec<MailKind> {
        let g = self.sent.lock().unwrap_or_else(|p| p.into_inner());
        g.iter()
            .filter(|m| m.to == address)
            .map(|m| m.kind.clone())
            .collect()
    }

    /// The code in the last mail sent to `address`, if it carried one.
    #[must_use]
    pub fn last_code_for(&self, address: &str) -> Option<String> {
        match self.sent_to(address).pop()? {
            MailKind::VerifyEmail { code, .. } | MailKind::ResetPassword { code, .. } => Some(code),
            _ => None,
        }
    }
}

impl Mailer for LogMailer {
    fn send(&self, mail: Mail) {
        if let MailKind::VerifyEmail { code, .. } | MailKind::ResetPassword { code, .. } =
            &mail.kind
        {
            // The one place a code is logged, on purpose: without a mail server,
            // the operator is the one who passes it on.
            tracing::warn!(
                "aucun serveur d'e-mail configuré — code pour {} : {code}",
                mail.to
            );
        }
        let mut g = self.sent.lock().unwrap_or_else(|p| p.into_inner());
        if g.len() == Self::KEEP {
            g.remove(0);
        }
        g.push(mail);
    }

    fn delivers(&self) -> bool {
        false
    }
}

/// How the connection to the mail server is protected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmtpSecurity {
    /// TLS from the first byte (port 465).
    Tls,
    /// Plain greeting, then mandatory upgrade to TLS (port 587).
    StartTls,
    /// No encryption: only for a mail server on this very machine.
    None,
}

/// How to reach a mail server.
#[derive(Clone)]
pub struct SmtpConfig {
    /// Host name.
    pub host: String,
    /// Port.
    pub port: u16,
    /// Encryption.
    pub security: SmtpSecurity,
    /// User name and password, if the server wants them.
    pub credentials: Option<(String, String)>,
    /// Sender, as `address` or `Name <address>`.
    pub from: String,
}

impl std::fmt::Debug for SmtpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmtpConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("security", &self.security)
            .field("authenticated", &self.credentials.is_some())
            .finish_non_exhaustive()
    }
}

/// Delivers through SMTP, in the background, trying again on failure.
#[derive(Debug)]
pub struct SmtpMailer {
    queue: mpsc::Sender<Mail>,
}

/// The connection itself, usable directly to test a configuration.
#[derive(Debug, Clone)]
pub struct Smtp {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
    server_name: String,
}

impl Smtp {
    /// Prepare to use `config`, signing mails as `server_name`. Connects only
    /// when a mail is sent.
    ///
    /// # Errors
    /// If the configuration makes no sense, in words.
    pub fn new(config: &SmtpConfig, server_name: &str) -> Result<Self, String> {
        let from: Mailbox = config
            .from
            .parse()
            .map_err(|e| format!("adresse d'expéditeur {:?} invalide : {e}", config.from))?;
        let tls = || {
            TlsParameters::new(config.host.clone())
                .map_err(|e| format!("configuration TLS impossible : {e}"))
        };
        let tls = match config.security {
            SmtpSecurity::Tls => Tls::Wrapper(tls()?),
            SmtpSecurity::StartTls => Tls::Required(tls()?),
            SmtpSecurity::None => Tls::None,
        };
        let mut builder =
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(config.host.clone())
                .port(config.port)
                .timeout(Some(TIMEOUT))
                .tls(tls);
        if let Some((user, password)) = &config.credentials {
            builder = builder.credentials(Credentials::new(user.clone(), password.clone()));
        }
        Ok(Self {
            transport: builder.build(),
            from,
            server_name: server_name.to_string(),
        })
    }

    /// Send one mail now.
    ///
    /// # Errors
    /// What went wrong, and whether trying again could help.
    pub async fn deliver(&self, mail: &Mail) -> Result<(), (String, bool)> {
        let to: Mailbox = mail
            .to
            .parse()
            .map_err(|_| ("adresse refusée".to_string(), false))?;
        let (subject, body) = mail.compose(&self.server_name);
        let message = Message::builder()
            .from(self.from.clone())
            .to(to)
            .subject(subject)
            .header(ContentType::TEXT_PLAIN)
            .body(body)
            .map_err(|e| (e.to_string(), false))?;
        match self.transport.send(message).await {
            Ok(_) => Ok(()),
            Err(e) => Err((e.to_string(), !e.is_permanent())),
        }
    }
}

impl SmtpMailer {
    /// Start delivering through `smtp`. Must be called within a Tokio runtime.
    #[must_use]
    pub fn start(smtp: Smtp) -> Self {
        Self::with_retries(smtp, RETRIES.to_vec())
    }

    fn with_retries(smtp: Smtp, retries: Vec<Duration>) -> Self {
        let (queue, mut inbox) = mpsc::channel::<Mail>(QUEUE);
        tokio::spawn(async move {
            while let Some(mail) = inbox.recv().await {
                // Each in its own task: one slow recipient must not hold up a
                // code someone is waiting for.
                tokio::spawn(deliver_patiently(smtp.clone(), mail, retries.clone()));
            }
        });
        Self { queue }
    }
}

async fn deliver_patiently(smtp: Smtp, mail: Mail, retries: Vec<Duration>) {
    let mut pauses = retries.into_iter();
    loop {
        match smtp.deliver(&mail).await {
            Ok(()) => return,
            Err((why, retry)) => match pauses.next().filter(|_| retry) {
                Some(pause) => {
                    tracing::warn!("envoi d'un e-mail impossible, nouvel essai : {why}");
                    tokio::time::sleep(pause).await;
                }
                None => {
                    tracing::error!("e-mail abandonné : {why}");
                    return;
                }
            },
        }
    }
}

impl Mailer for SmtpMailer {
    fn send(&self, mail: Mail) {
        if self.queue.try_send(mail).is_err() {
            tracing::error!("trop d'e-mails en attente : un message est abandonné");
        }
    }

    fn delivers(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    /// A minimal mail server that hands over what it receives, after refusing
    /// the first `refusals` attempts with a temporary error.
    async fn smtp_server(mut refusals: usize) -> (u16, mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let (r, mut w) = sock.into_split();
                let mut lines = BufReader::new(r).lines();
                w.write_all(b"220 test\r\n").await.unwrap();
                let mut data: Option<String> = None;
                while let Ok(Some(line)) = lines.next_line().await {
                    if let Some(text) = &mut data {
                        if line == "." {
                            tx.send(data.take().unwrap()).unwrap();
                            w.write_all(b"250 ok\r\n").await.unwrap();
                        } else {
                            text.push_str(&line);
                            text.push('\n');
                        }
                        continue;
                    }
                    let reply = match line.split(' ').next().unwrap() {
                        "EHLO" => "250-test\r\n250 8BITMIME\r\n",
                        "MAIL" if refusals > 0 => {
                            refusals -= 1;
                            "451 later\r\n"
                        }
                        "DATA" => {
                            data = Some(String::new());
                            "354 go\r\n"
                        }
                        "QUIT" => "221 bye\r\n",
                        _ => "250 ok\r\n",
                    };
                    w.write_all(reply.as_bytes()).await.unwrap();
                }
            }
        });
        (port, rx)
    }

    fn config(port: u16) -> SmtpConfig {
        SmtpConfig {
            host: "127.0.0.1".into(),
            port,
            security: SmtpSecurity::None,
            credentials: None,
            from: "Chez Sano <ova@example.org>".into(),
        }
    }

    fn code_mail() -> Mail {
        Mail {
            to: "alice@example.com".into(),
            kind: verify(),
        }
    }

    fn verify() -> MailKind {
        MailKind::VerifyEmail {
            handle: "alice".into(),
            code: "ABCD-EFGH".into(),
        }
    }

    #[tokio::test]
    async fn a_code_is_delivered_even_after_a_hiccup() {
        let (port, mut inbox) = smtp_server(1).await;
        let smtp = Smtp::new(&config(port), "Chez Sano").unwrap();
        let mailer = SmtpMailer::with_retries(smtp, vec![Duration::from_millis(10)]);
        assert!(mailer.delivers());
        mailer.send(code_mail());
        let mail = tokio::time::timeout(Duration::from_secs(5), inbox.recv())
            .await
            .expect("in time")
            .unwrap();
        assert!(mail.contains("ABCD-EFGH"), "{mail}");
        assert!(mail.contains("alice@example.com"));
        assert!(mail.contains("ova@example.org"));
    }

    #[tokio::test]
    async fn an_unreachable_server_is_reported_not_hidden() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().port()
        };
        let smtp = Smtp::new(&config(port), "Ova").unwrap();
        let (_, retry) = smtp.deliver(&code_mail()).await.unwrap_err();
        assert!(retry, "worth another try");
        let nobody = Mail {
            to: "pas une adresse".into(),
            kind: MailKind::Test,
        };
        assert!(!smtp.deliver(&nobody).await.unwrap_err().1);
    }

    #[test]
    fn bad_senders_are_caught_at_startup() {
        let mut c = config(25);
        c.from = "n'importe quoi".into();
        assert!(Smtp::new(&c, "Ova").is_err());
    }

    #[test]
    fn every_mail_reads_well_and_nothing_secret_is_logged() {
        for kind in [
            verify(),
            MailKind::ResetPassword {
                handle: "alice".into(),
                code: "ABCD-EFGH".into(),
            },
            MailKind::AlreadyRegistered,
            MailKind::PasswordChanged,
            MailKind::Test,
        ] {
            let mail = Mail {
                to: "a@b.c".into(),
                kind,
            };
            let (subject, body) = mail.compose("Chez Sano");
            assert!(subject.starts_with("Chez Sano — ") && subject.len() < 100);
            assert!(!body.contains(" \n") && body.ends_with('\n'), "{body}");
            assert!(!format!("{mail:?}").contains("ABCD"));
        }
    }

    #[test]
    fn the_log_mailer_remembers_codes() {
        let m = LogMailer::new();
        assert!(!m.delivers());
        m.send(code_mail());
        assert_eq!(
            m.last_code_for("alice@example.com").as_deref(),
            Some("ABCD-EFGH")
        );
        assert_eq!(m.last_code_for("bob@example.com"), None);
    }
}
