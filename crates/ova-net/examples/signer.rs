//! Signs a version of Ova before it is published (docs/PUBLIER.md):
//!
//! ```sh
//! cargo run -p ova-net --example signer -- cle <fichier>           # une fois
//! cargo run -p ova-net --example signer -- <fichier de la clé> <dossier> <version>
//! ```
//!
//! The second writes `SHA256SUMS` and its signature beside the files of the folder.
#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
use std::io::Write;
use std::path::Path;

use minisign::{KeyAlgorithm, KeyPair, PublicKey, SecretKeyBox};
use ova_net::update::{Release, Updates, Version, SIGNATURE, SUMS};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["cle", file] => new_key(Path::new(file)),
        [key, folder, version] => {
            let version = version.trim_start_matches('v').parse();
            let version = version.map_err(|()| "une version s'écrit 1.2.3")?;
            sign(Path::new(key), Path::new(folder), version)
        }
        _ => Err("signer cle <fichier> | signer <clé> <dossier> <version>".into()),
    }
}

/// A new pair of keys; the secret one can be read by its owner only.
fn new_key(file: &Path) -> Result<(), Box<dyn Error>> {
    let pair = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519)?;
    let mut options = fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let secret = pair
        .sk
        .to_box(Some("signature des versions d'Ova : clé SECRÈTE"))?;
    let mut out = options.open(file)?;
    out.write_all(secret.into_string().as_bytes())?;
    out.sync_all()?;
    println!(
        "Clé secrète : {}. Gardez-en une copie hors ligne : sans elle, plus aucune mise à jour \
         ne sera acceptée.\nÀ mettre dans dist/ova.pub :\n",
        file.display()
    );
    print!("{}", pair.pk.to_box()?.into_string());
    Ok(())
}

fn sign(key: &Path, folder: &Path, version: Version) -> Result<(), Box<dyn Error>> {
    let secret = SecretKeyBox::from_string(&fs::read_to_string(key)?)?;
    let secret = secret.into_unencrypted_secret_key()?;
    let mut files = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "nom illisible")?;
        if name.starts_with("SHA256SUMS") || !entry.file_type()?.is_file() {
            continue;
        }
        let sum = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, &fs::read(entry.path())?);
        files.push((name, sum.as_ref().try_into()?));
    }
    if files.is_empty() {
        return Err("rien à signer dans ce dossier".into());
    }
    files.sort();
    let list = Release::list(version, &files);
    let public = PublicKey::from_secret_key(&secret)?;
    let comment = format!("Ova {version}");
    let signature = minisign::sign(
        Some(&public),
        &secret,
        list.as_bytes(),
        Some(&comment),
        None,
    )?;
    fs::write(folder.join(SUMS), &list)?;
    fs::write(folder.join(SIGNATURE), signature.into_string())?;
    print!("{list}");

    // What programs already installed will make of it.
    let place = folder.to_str().ok_or("dossier illisible")?;
    std::env::set_var("OVA_UPDATE_URL", place);
    let read = Updates::usual().latest()?;
    println!(
        "Signé : Ova {}, reconnu par la clé de dist/ova.pub.",
        read.version
    );
    Ok(())
}
