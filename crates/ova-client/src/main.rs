//! The `ova` program.
#![forbid(unsafe_code)]

use std::path::Path;
use std::process::{Command, ExitCode};

use ova_client::{Config, Ending, Options, Paths, State};
use ova_net::update::{by_hand, clean_up, Updates, Version};
use ova_net::ServerAddr;

const HELP: &str = "\
Ova — discuter, s'appeler et partager, dans un terminal.

  ova                 revenir au dernier serveur utilisé
  ova <adresse>       se connecter à un serveur : exemple.fr, exemple.fr:24454
                      ou le lien complet ova://… donné par qui le tient
  ova fichiers        où sont les réglages et les fichiers reçus
  ova maj             installer la dernière version d'Ova
  ova version         la version
  ova aide            ce texte

  OVA_HOME=dossier    tout garder dans ce dossier (clé USB, essais)
  OVA_LOG=fichier     y noter ce qui se passe, pour comprendre un problème ;
                      ni vos messages ni vos mots de passe n'y figurent

Dans Ova, F1 montre toutes les touches et Ctrl+K cherche tout.";

enum Wish {
    Run(Option<ServerAddr>),
    Say(String),
    Update,
}

fn wish(args: &[String]) -> Result<Wish, String> {
    let paths = || {
        let p = Paths::usual();
        format!(
            "Réglages   {}\nMémoire    {}\nImages     {}\nReçus      {}",
            p.config.display(),
            p.state.display(),
            p.cache.display(),
            p.downloads.display()
        )
    };
    match args {
        [] => Ok(Wish::Run(None)),
        [one] => match one.as_str() {
            "aide" | "help" | "-h" | "--help" => Ok(Wish::Say(HELP.into())),
            "version" | "-V" | "--version" => {
                Ok(Wish::Say(format!("ova {}", env!("CARGO_PKG_VERSION"))))
            }
            "fichiers" => Ok(Wish::Say(paths())),
            "maj" | "update" | "--update" => Ok(Wish::Update),
            option if option.starts_with('-') => Err(format!("option inconnue : {option}")),
            address => match address.parse() {
                Ok(address) => Ok(Wish::Run(Some(address))),
                Err(e) => Err(ova_client::app::explain(&e)),
            },
        },
        _ => Err("une seule adresse à la fois".into()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let outcome = wish(&args).and_then(|wish| match wish {
        Wish::Say(text) => {
            println!("{text}");
            Ok(())
        }
        Wish::Update => update(),
        Wish::Run(address) => start(address),
    });
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ova : {e}\n(« ova aide » montre comment s'en servir)");
            ExitCode::FAILURE
        }
    }
}

fn update() -> Result<(), String> {
    let done = by_hand("ova", &Updates::usual(), &mut |text| println!("{text}"));
    match done.map_err(|e| e.to_string())? {
        Some(version) => println!("Ova {version} est installé."),
        None => println!("Vous avez la dernière version : {}.", Version::current()),
    }
    Ok(())
}

/// Note what happens in the file named by `OVA_LOG`, if there is one.
fn keep_a_log() -> Result<(), String> {
    let Some(path) = std::env::var_os("OVA_LOG").filter(|p| !p.is_empty()) else {
        return Ok(());
    };
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options
        .open(&path)
        .map_err(|e| format!("OVA_LOG : {} : {e}", path.to_string_lossy()))?;
    // The sound library takes every device let go for a failure.
    let wanted = "warn,pulseaudio=off,ova=debug,ova_client=debug,ova_media=debug,ova_net=debug";
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(wanted))
        .with_ansi(false)
        .with_writer(std::sync::Arc::new(file))
        .init();
    tracing::info!(
        "ova {} sur {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS
    );
    Ok(())
}

fn start(address: Option<ServerAddr>) -> Result<(), String> {
    keep_a_log()?;
    clean_up();
    let paths = Paths::usual();
    let config = Config::load(&paths.config).map_err(|e| e.to_string())?;
    let state = State::load(&paths.state).map_err(|e| e.to_string())?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let outcome = runtime.block_on(ova_client::run(Options {
        paths,
        config,
        state,
        address,
    }));
    // A file being read somewhere must not keep the program.
    runtime.shutdown_background();
    match outcome? {
        Ending::Quit => Ok(()),
        Ending::Restart(program) => begin_again(&program),
    }
}

/// Leave the place to the new version: it goes back to the last server used.
#[cfg(unix)]
fn begin_again(program: &Path) -> Result<(), String> {
    let e = std::os::unix::process::CommandExt::exec(&mut Command::new(program));
    Err(format!("{} : {e}", program.display()))
}

/// The same where a program cannot become another: this one waits for it, since
/// whatever started it waits for this one.
#[cfg(not(unix))]
fn begin_again(program: &Path) -> Result<(), String> {
    let status = Command::new(program).status();
    let status = status.map_err(|e| format!("{} : {e}", program.display()))?;
    std::process::exit(status.code().unwrap_or(1));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wish_of(args: &[&str]) -> Result<Wish, String> {
        let args: Vec<String> = args.iter().map(ToString::to_string).collect();
        wish(&args)
    }

    #[test]
    fn arguments_are_understood() {
        assert!(matches!(wish_of(&[]), Ok(Wish::Run(None))));
        let Ok(Wish::Run(Some(a))) = wish_of(&["exemple.fr"]) else {
            panic!("an address");
        };
        assert_eq!(a.to_string(), "exemple.fr:24454");
        assert!(matches!(wish_of(&["--help"]), Ok(Wish::Say(t)) if t.contains("Ctrl+K")));
        assert!(matches!(wish_of(&["version"]), Ok(Wish::Say(_))));
        for bad in [&["--rapide"][..], &["a:b:c"], &["a", "b"]] {
            assert!(wish_of(bad).is_err(), "{bad:?}");
        }
    }
}
