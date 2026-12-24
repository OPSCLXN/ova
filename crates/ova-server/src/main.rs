//! The Ova server binary: configuration, startup, and the operator's commands.

#![forbid(unsafe_code)]

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use ova_net::update::{by_hand, clean_up, Updates};
use ova_net::{Server, ServerAddr};
use ova_server::config::{Config, VARIABLES};
use ova_server::mail::{LogMailer, Mail, MailKind, Mailer, Smtp, SmtpMailer};
use ova_server::state::{Keys, StateLock};
use ova_server::{admin::Admin, serve, Db, ServerError, Service};
use ova_store::BlobStore;
use tracing_subscriber::EnvFilter;

const USAGE: &str = "\
ova-server — le serveur d'Ova

  ova-server                        démarrer le serveur
  ova-server lien                   afficher le lien à donner aux utilisateurs
  ova-server test-mail <adresse>    vérifier l'envoi d'e-mails
  ova-server sauvegarde <fichier>   copier la base de données, même en service
  ova-server verifier <adresse>     activer un compte sans passer par l'e-mail
  ova-server code <adresse>         créer un code de réinitialisation du mot de passe
  ova-server sans-2fa <adresse>     désactiver la double authentification d'un compte
  ova-server maj                    installer la dernière version
  ova-server version

Réglages, par variables d'environnement (toutes facultatives). S'il n'y en a aucune, ce
sont celles du service installé sur cet ordinateur, dans /etc/ova-server.env :
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("ova-server : {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(command(&args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ova-server : {e}");
            ExitCode::FAILURE
        }
    }
}

async fn command(args: &[&str]) -> Result<(), ServerError> {
    match args {
        ["version" | "--version" | "-V"] => {
            println!("ova-server {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        ["help" | "aide" | "--help" | "-h"] => {
            print!("{USAGE}");
            for (name, meaning) in VARIABLES {
                println!("  {name:<24}{meaning}");
            }
            return Ok(());
        }
        _ => {}
    }
    let config = Config::usual().map_err(ServerError::Other)?;
    match args {
        // Files made now would not belong to the user that the service runs as.
        [] if config.installed => Err(ServerError::Other(
            "le serveur est installé comme service sur cet ordinateur :\n  \
             systemctl start ova-server     le démarrer\n  \
             journalctl -u ova-server       voir ce qu'il dit"
                .into(),
        )),
        [] => run(config).await,
        ["maj" | "update"] => {
            let place = config.updates;
            let done = tokio::task::spawn_blocking(move || {
                let updates = Updates::at(place.as_deref());
                by_hand("ova-server", &updates, &mut |text| println!("{text}"))
            });
            let done = done.await.map_err(|e| ServerError::Other(e.to_string()))?;
            match done.map_err(|e| ServerError::Other(e.to_string()))? {
                Some(version) => println!(
                    "Ova {version} est installé, et servira au prochain démarrage du serveur{}.",
                    if cfg!(target_os = "linux") {
                        " : systemctl restart ova-server"
                    } else {
                        ""
                    }
                ),
                None => println!("C'est la dernière version : {}.", env!("CARGO_PKG_VERSION")),
            }
            Ok(())
        }
        ["lien"] => {
            let keys = Keys::load(&config.state_dir)?;
            println!("{}", link(&config, &keys));
            Ok(())
        }
        ["test-mail", to] => test_mail(&config, to).await,
        ["sauvegarde", file] => {
            let file = PathBuf::from(file);
            admin(&config)?.backup(file.clone()).await?;
            println!("Base copiée dans {}.", file.display());
            println!(
                "Sauvegardez aussi {} : sans ses clés, la copie ne suffit pas, et il contient \
                 les fichiers joints.",
                config.state_dir.display()
            );
            Ok(())
        }
        ["verifier", email] => {
            let handle = admin(&config)?.verify_email(email).await?;
            println!("Le compte @{handle} est activé.");
            Ok(())
        }
        ["code", email] => {
            let code = admin(&config)?.reset_code(email).await?;
            println!("{code}");
            println!(
                "Valable 30 minutes, dans « mot de passe oublié ». Assurez-vous de le donner au \
                 propriétaire du compte."
            );
            Ok(())
        }
        ["sans-2fa", email] => {
            let handle = admin(&config)?.disable_second_factor(email).await?;
            println!("Le compte @{handle} n'a plus de double authentification.");
            Ok(())
        }
        _ => Err(ServerError::Other(
            "commande inconnue ou incomplète (voir : ova-server help)".into(),
        )),
    }
}

fn admin(config: &Config) -> Result<Admin, ServerError> {
    if !config.db.is_file() {
        return Err(ServerError::Other(format!(
            "pas de base de données dans {} (OVA_STATE_DIR ou OVA_DB)",
            config.db.display()
        )));
    }
    let keys = Keys::load_or_create(&config.state_dir)?;
    Ok(Admin::new(Db::open(&config.db)?, keys.master))
}

/// What users paste into their client.
fn link(config: &Config, keys: &Keys) -> String {
    let host = match &config.public_host {
        Some(host) => host.clone(),
        None if !config.addr.ip().is_unspecified() => config.addr.ip().to_string(),
        None => "ADRESSE-DU-SERVEUR".to_string(),
    };
    let mut addr = ServerAddr::new(host, config.addr.port());
    addr.fingerprint = Some(keys.identity.fingerprint());
    addr.link()
}

async fn test_mail(config: &Config, to: &str) -> Result<(), ServerError> {
    let Some(smtp) = &config.smtp else {
        return Err(ServerError::Other(
            "aucun serveur d'e-mail configuré : définissez OVA_SMTP_HOST".into(),
        ));
    };
    let smtp = Smtp::new(smtp, &config.settings.name).map_err(ServerError::Other)?;
    let mail = Mail {
        to: to.to_string(),
        kind: MailKind::Test,
    };
    smtp.deliver(&mail)
        .await
        .map_err(|(why, _)| ServerError::Other(format!("envoi impossible : {why}")))?;
    println!("Le serveur d'e-mail a accepté le message pour {to}.");
    Ok(())
}

/// Say what happens: in colours to a person, plainly to a file. The system's own journal
/// knows the time.
fn keep_a_log() {
    let wanted = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let log = tracing_subscriber::fmt()
        .with_env_filter(wanted)
        .with_ansi(std::io::stdout().is_terminal());
    if std::env::var_os("JOURNAL_STREAM").is_some() {
        log.without_time().init();
    } else {
        log.init();
    }
}

async fn run(config: Config) -> Result<(), ServerError> {
    keep_a_log();
    clean_up();
    let _lock = StateLock::acquire(&config.state_dir)?;
    let keys = Keys::load_or_create(&config.state_dir)?;
    let db = Db::open(&config.db)?;
    let store = BlobStore::with_limit(config.state_dir.join("blobs"), config.storage_limit)?;
    let mailer: Arc<dyn Mailer> = match &config.smtp {
        Some(smtp) => {
            let smtp = Smtp::new(smtp, &config.settings.name).map_err(ServerError::Other)?;
            Arc::new(SmtpMailer::start(smtp))
        }
        None => Arc::new(LogMailer::new()),
    };
    let server = Server::bind(config.addr, &keys.identity)?;

    tracing::info!(
        "{} {} écoute sur {} (QUIC, donc UDP)",
        config.settings.name,
        env!("CARGO_PKG_VERSION"),
        server.local_addr()?
    );
    tracing::info!("lien à donner aux utilisateurs : {}", link(&config, &keys));
    if config.public_host.is_none() && config.addr.ip().is_unspecified() {
        tracing::info!("(définissez OVA_PUBLIC_HOST pour y faire figurer la bonne adresse)");
    }
    if config.smtp.is_none() {
        tracing::warn!(
            "aucun serveur d'e-mail : les codes de réinitialisation iront dans ce journal"
        );
    }
    tell_the_system_we_are_ready();
    let service = Service::new(db, store, mailer, keys.master, config.settings);
    serve(server, service, config.capacity, stop_signal()).await?;
    tracing::info!("arrêté");
    Ok(())
}

/// Whoever starts the server through systemd is answered once it works, or that it does
/// not (`Type=notify`).
fn tell_the_system_we_are_ready() {
    #[cfg(target_os = "linux")]
    {
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::net::{SocketAddr, UnixDatagram};
        let Some(place) = std::env::var_os("NOTIFY_SOCKET") else {
            return;
        };
        let address = match place.as_bytes().strip_prefix(b"@") {
            Some(name) => SocketAddr::from_abstract_name(name),
            None => SocketAddr::from_pathname(&place),
        };
        let sent = address.and_then(|to| UnixDatagram::unbound()?.send_to_addr(b"READY=1", &to));
        if let Err(e) = sent {
            tracing::warn!("systemd ne saura pas que le serveur est prêt : {e}");
        }
    }
}

/// Resolves when the operating system or the operator asks the server to stop.
async fn stop_signal() {
    let interrupt = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => {}
        () = terminate => {}
    }
}
