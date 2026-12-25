//! Going to a server, knowing it again, logging in, and staying connected.

use std::time::{Duration, Instant};

use ova_net::{Client, CloseCode, Fingerprint, NetError, ServerAddr};
use ova_proto::{ClientMsg, MessageTarget, ServerInfo, ServerMsg};
use tokio::sync::mpsc;

use super::command::{BrowseKind, Command, FormKind, Question};
use super::dialog::{Dialog, Page};
use super::{App, AppEvent, Focus, Refusal, Why};
use crate::config::address_only;
use crate::model::Model;
use crate::remote::{LinkStats, NetEvent, Remote};

/// How things stand with the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Trying.
    Connecting,
    /// Connected.
    Online,
    /// Cut off, for this reason, until the next attempt if there is one.
    Offline(String, Option<Instant>),
}

/// The server the user chose.
#[derive(Debug)]
pub struct Link {
    /// Where it is, and its fingerprint.
    pub address: ServerAddr,
    /// The way to it.
    pub remote: Remote,
    /// Tells what comes from it from what came from a former one.
    pub generation: u64,
    /// How things stand.
    pub status: Status,
    /// What it says of itself.
    pub info: Option<ServerInfo>,
    /// The quality of the connection, looked at from time to time.
    pub stats: Option<LinkStats>,
}

impl Link {
    /// Its name, or its address until it says it.
    pub fn name(&self) -> String {
        match &self.info {
            Some(info) if !info.name.is_empty() => info.name.clone(),
            _ => address_only(&self.address),
        }
    }
}

/// How this device is called in the list of the user's devices. It says nothing
/// of who they are.
pub fn device_name() -> String {
    let system = match std::env::consts::OS {
        "linux" => "Linux",
        "windows" => "Windows",
        "macos" => "macOS",
        other => other,
    };
    let program = std::env::var("TERM_PROGRAM").unwrap_or_default();
    let term = std::env::var("TERM").unwrap_or_default();
    let terminal = if program.is_empty() {
        term.trim_start_matches("xterm-")
            .trim_end_matches("-256color")
    } else {
        program.as_str()
    };
    match terminal {
        "" | "256color" | "xterm" => system.into(),
        t => format!("{system} · {}", t.chars().take(24).collect::<String>()),
    }
}

/// What went wrong, for people.
pub fn explain(e: &NetError) -> String {
    match e {
        NetError::Tls(_) => "la connexion chiffrée n'a pas pu s'établir".into(),
        NetError::WrongCertificate => "ce n'est pas le serveur attendu".into(),
        NetError::IncompatibleVersion => {
            "ce serveur parle une autre version d'Ova : mettez à jour l'un des deux".into()
        }
        NetError::Address(a, why) => format!("adresse « {a} » : {why}"),
        NetError::Fingerprint(_) => {
            "l'empreinte à la fin du lien est incomplète : 64 chiffres et lettres de a à f".into()
        }
        NetError::Resolve(name, _) => format!("le nom « {name} » est introuvable"),
        NetError::Timeout => "le serveur ne répond pas".into(),
        NetError::Closed(code) => match code {
            CloseCode::Normal | CloseCode::Shutdown => "le serveur redémarre".into(),
            CloseCode::Protocol => "le serveur n'a pas compris ce programme".into(),
            CloseCode::Busy => "trop de connexions à la fois".into(),
            CloseCode::Lagging => "la connexion était trop lente".into(),
            CloseCode::SessionEnded => "la session a été fermée".into(),
            CloseCode::Unauthenticated => "la connexion est restée inutilisée".into(),
        },
        NetError::Io(e) => super::plain_io(e),
        NetError::Connect(_) => "cette adresse ne peut pas être jointe".into(),
        NetError::Connection(_) | NetError::Write(_) | NetError::Read(_) => {
            "la connexion a été coupée".into()
        }
        NetError::Proto(_) | NetError::Datagram(_) => "le serveur a répondu de travers".into(),
    }
}

/// A fingerprint on four lines, easier to compare.
fn in_lines(f: Fingerprint) -> String {
    let groups = f.grouped();
    let lines: Vec<String> = groups.chunks(4).map(|c| c.join(" ")).collect();
    lines.join("\n")
}

impl App {
    /// Begin: with `address` if one was given, with the last server used
    /// otherwise, or by choosing one.
    pub fn start(&mut self, address: Option<ServerAddr>) {
        let last = self.state.servers.first();
        let last = last
            .filter(|s| s.token.is_some())
            .map(|s| s.address.clone());
        match address.or(last) {
            Some(address) => self.go_to(address),
            None => self.choose_server(),
        }
    }

    /// Show the servers known.
    pub(super) fn choose_server(&mut self) {
        self.close_all();
        self.open_browse(BrowseKind::KnownServers);
    }

    /// Go to a server, making sure who it is.
    pub(super) fn go_to(&mut self, address: ServerAddr) {
        let known = self.state.find(&address).map(|s| s.fingerprint);
        match (address.fingerprint, known) {
            (Some(given), Some(known)) if given != known => {
                self.identity_changed(address, known, given);
            }
            (Some(f), _) | (None, Some(f)) => self.connect(address, f),
            (None, None) => self.probe(address),
        }
    }

    /// Ask a server for its identity, for the user to accept.
    pub(super) fn probe(&mut self, address: ServerAddr) {
        self.close_all();
        self.last_request += 1;
        let request = self.last_request;
        self.probing = Some((request, address_only(&address)));
        let events = self.events.clone();
        tokio::spawn(async move {
            let asked = ServerAddr::new(address.host.clone(), address.port);
            let answer = Client::probe(&asked).await;
            let answer = answer.map_err(|e| explain(&e));
            let _ = events.send(AppEvent::Probed(request, asked, answer)).await;
        });
    }

    pub(super) fn probed(
        &mut self,
        request: u64,
        address: ServerAddr,
        answer: Result<Fingerprint, String>,
    ) {
        if self.probing.as_ref().map(|(r, _)| *r) != Some(request) {
            return; // given up meanwhile
        }
        self.probing = None;
        let place = address_only(&address);
        let fingerprint = match answer {
            Ok(f) => f,
            Err(why) => {
                self.choose_server();
                self.open_form(FormKind::AddServer(place.clone()));
                if let Some(Dialog::Form(_, form)) = self.layers.last_mut().map(|l| &mut l.dialog) {
                    form.error = Some(format!("{place} : {why}."));
                }
                return;
            }
        };
        match self.state.find(&address).map(|s| s.fingerprint) {
            Some(known) if known != fingerprint => {
                self.identity_changed(address, known, fingerprint);
            }
            _ => self.question(Question {
                title: "Première visite".into(),
                text: format!(
                    "Voici l'empreinte de {place} :\n\n{}\n\nSi vous le pouvez, comparez-la avec celle que donne la personne qui tient ce serveur (commande « ova-server lien »). Ova la retiendra, et vous préviendra si elle change un jour.",
                    in_lines(fingerprint)
                ),
                yes: "Continuer".into(),
                danger: false,
                then: Command::Trust(address, fingerprint),
            }),
        }
    }

    /// The server is not the one that was there before.
    fn identity_changed(&mut self, address: ServerAddr, known: Fingerprint, new: Fingerprint) {
        self.question(Question {
            title: "⚠ Ce serveur a changé d'identité".into(),
            text: format!(
                "{} ne présente plus la même empreinte. Soit le serveur a été réinstallé, soit quelqu'un se fait passer pour lui pour lire vos messages et votre mot de passe.\n\nConnue :\n{}\n\nNouvelle :\n{}\n\nNe continuez que si la personne qui tient ce serveur vous confirme la nouvelle.",
                address_only(&address),
                in_lines(known),
                in_lines(new)
            ),
            yes: "La nouvelle est la bonne".into(),
            danger: true,
            then: Command::Trust(address, new),
        });
    }

    /// Connect to a server whose identity is known.
    pub(super) fn connect(&mut self, address: ServerAddr, fingerprint: Fingerprint) {
        tracing::info!("vers {}", address_only(&address));
        self.disconnect();
        self.close_all();
        self.probing = None;
        let known = self.state.visit(&address, fingerprint);
        // An address may be written in several ways; keep the latest.
        known.address = ServerAddr {
            fingerprint: Some(fingerprint),
            ..address
        };
        let (address, token) = (known.address.clone(), known.token.clone());
        self.save_state();
        self.generation += 1;
        let generation = self.generation;
        let (tx, mut rx) = mpsc::channel(256);
        match Remote::start(address.clone(), fingerprint, token, tx) {
            Ok(remote) => {
                let events = self.events.clone();
                tokio::spawn(async move {
                    while let Some(e) = rx.recv().await {
                        if events.send(AppEvent::Net(generation, e)).await.is_err() {
                            break;
                        }
                    }
                });
                self.link = Some(Link {
                    address,
                    remote,
                    generation,
                    status: Status::Connecting,
                    info: None,
                    stats: None,
                });
            }
            Err(e) => {
                self.complain(explain(&e));
                self.choose_server();
            }
        }
    }

    /// Leave the server, whatever was going on.
    pub(super) fn disconnect(&mut self) {
        self.signed_in = false;
        if let Some(link) = self.link.take() {
            tokio::spawn(async move { link.remote.close().await });
        }
        self.forget_conversations();
    }

    /// Leave the server and choose another.
    pub(super) fn leave_server(&mut self) {
        self.probing = None;
        self.disconnect();
        self.choose_server();
    }

    fn forget_conversations(&mut self) {
        // Whatever was asked concerns no one any more.
        self.pending.clear();
        self.hang_up_locally();
        self.ringing = None;
        self.syncing = false;
        self.loading_older = None;
        self.seeking = None;
        self.notified.clear();
        self.model = Model::default();
        self.current = None;
        self.views.clear();
        self.composers.clear();
        self.unsent.clear();
        self.reloading.clear();
        self.reload_again.clear();
        self.pictures.clear();
        self.focus = Focus::Composer;
    }

    /// Whether requests can be sent.
    pub(super) fn online(&self) -> bool {
        self.link
            .as_ref()
            .is_some_and(|l| l.status == Status::Online)
    }

    pub(super) fn on_net(&mut self, generation: u64, event: NetEvent) {
        let Some(link) = self.link.as_mut().filter(|l| l.generation == generation) else {
            return;
        };
        match event {
            NetEvent::Connecting => link.status = Status::Connecting,
            NetEvent::Connected {
                info,
                sync,
                meanwhile,
            } => {
                tracing::info!("connecté, serveur en version {}", info.version);
                link.status = Status::Online;
                let name = info.name.clone();
                link.info = Some(info);
                let address = link.address.clone();
                if let Some(known) = self.state.servers.first_mut() {
                    if known.address == address && known.name != name {
                        known.name = name;
                        self.save_state();
                    }
                }
                match sync {
                    Some(sync) => {
                        self.take_in(ServerMsg::clone(&sync));
                        self.after_sync(&sync);
                        for event in meanwhile {
                            self.call_event(&event);
                            let out = self.model.apply_early(event, Instant::now());
                            self.deal_with(out);
                        }
                    }
                    // A session the server no longer knows was forgotten just
                    // before, with an explanation.
                    None if self.layers.is_empty() => self.open_form(FormKind::Login),
                    None => {}
                }
            }
            NetEvent::Reply { id, msg } => self.on_reply(id, msg),
            NetEvent::Event(msg) => self.take_in(msg),
            NetEvent::SessionExpired => {
                self.forget_session();
                self.complain("Votre session est terminée : reconnectez-vous.");
            }
            NetEvent::Disconnected { why, retry } => self.cut_off(&why, retry),
        }
    }

    fn cut_off(&mut self, why: &NetError, retry: Option<Duration>) {
        tracing::info!("coupé : {why} ; nouvel essai : {retry:?}");
        let until = retry.map(|r| Instant::now() + r);
        let Some(link) = &mut self.link else { return };
        link.status = Status::Offline(explain(why), until);
        link.stats = None;
        let address = link.address.clone();
        self.fail_pending();
        self.pause_call();
        match why {
            NetError::WrongCertificate => {
                let place = address_only(&address);
                self.disconnect();
                self.close_all();
                self.question(Question {
                    title: "⚠ Ce n'est pas le serveur attendu".into(),
                    text: format!(
                        "À l'adresse {place} répond un serveur dont l'empreinte n'est pas celle que vous connaissez. Il a peut-être été réinstallé ; mais quelqu'un peut aussi se faire passer pour lui. Rien ne lui a été envoyé.\n\nVoulez-vous voir sa nouvelle empreinte pour la vérifier avec la personne qui le tient ?"
                    ),
                    yes: "Voir la nouvelle empreinte".into(),
                    danger: true,
                    then: Command::ProbeAgain(address),
                });
            }
            NetError::IncompatibleVersion => {
                self.disconnect();
                self.choose_server();
                self.complain(explain(why));
                self.look_for_update(Why::Needed);
            }
            // Shown on the waiting screen or the first line, with the next
            // attempt.
            _ => {}
        }
    }

    /// Password (and code) accepted.
    pub(super) fn logged_in(&mut self, reply: ServerMsg) {
        let ServerMsg::LoginOk { session } = reply else {
            return;
        };
        let token = ova_proto::Secret::from(session.token);
        if let Some(link) = &self.link {
            link.remote.set_token(Some(token.clone()));
        }
        let email = self.credentials.take().map(|(email, _)| email);
        if let Some(known) = self.state.servers.first_mut() {
            known.token = Some(token);
            if let Some(email) = email {
                known.email = email;
            }
        }
        self.save_state();
        self.syncing = true;
        self.ask(ClientMsg::Sync, |app, answer| {
            app.syncing = false;
            match answer {
                Ok(sync) => app.after_sync(&sync),
                // The session is known from now on: coming back is enough.
                Err(e) if e.lost => {}
                Err(e) => {
                    app.complain(e.text);
                    app.dialog_closed();
                }
            }
        });
    }

    /// The whole state just came: complete it, and pick up where things were.
    fn after_sync(&mut self, sync: &ServerMsg) {
        if !matches!(sync, ServerMsg::Synced { .. }) {
            return;
        }
        let first = !self.signed_in;
        self.signed_in = true;
        if first {
            self.close_all();
        }
        let missing: Vec<u64> = self
            .model
            .guilds
            .iter()
            .filter(|g| g.details.is_none())
            .map(|g| g.summary.id)
            .collect();
        for server in missing {
            self.reload(server);
        }
        self.pictures.retry();
        let last = self.state.servers.first().and_then(|s| s.last);
        let known = |t: &MessageTarget| self.model.knows(*t);
        let target = self
            .current
            .or(last)
            .filter(known)
            .or_else(|| self.somewhere());
        match target {
            Some(target) if Some(target) != self.current => self.show(target),
            Some(target) => self.load_history(target),
            None => {
                self.current = None;
                self.focus = Focus::Sidebar;
            }
        }
        self.send_unsent();
        self.resume_call();
    }

    /// A conversation to begin with.
    pub(super) fn somewhere(&self) -> Option<MessageTarget> {
        let dm = self.model.dms.first().map(|d| MessageTarget::Dm(d.id));
        dm.or_else(|| {
            let mut channels: Vec<_> = self.model.channel_servers.keys().copied().collect();
            channels.sort_unstable();
            channels.first().map(|c| MessageTarget::Channel(*c))
        })
    }

    /// Forget who the user is on this device.
    pub(super) fn forget_session(&mut self) {
        self.forget_conversations();
        self.signed_in = false;
        if let Some(link) = &self.link {
            link.remote.set_token(None);
        }
        if let Some(known) = self.state.servers.first_mut() {
            known.token = None;
            known.last = None;
        }
        self.save_state();
        self.close_all();
        super::pictures::forget(self.paths.cache.join("images"));
        if self.link.is_some() {
            self.open_form(FormKind::Login);
        }
    }

    pub(super) fn log_out(&mut self) {
        self.ask(ClientMsg::Logout, |app, answer| {
            if let Err(Refusal { lost: true, .. }) = answer {
                app.complain("Hors ligne : la session sera oubliée ici, mais pas sur le serveur.");
            }
            app.forget_session();
        });
    }

    /// How to recognise this server, to be passed on.
    pub(super) fn show_identity(&mut self) {
        let Some(link) = &self.link else { return };
        let Some(fingerprint) = link.address.fingerprint else {
            return;
        };
        let base = self.theme.on_panel();
        let line = |t: String, style| ova_ui::Line::new().with(t, style);
        let version = link
            .info
            .as_ref()
            .map(|i| i.version.clone())
            .unwrap_or_default();
        let mut lines = vec![
            line(link.name(), base.fg(self.theme.accent)),
            line(
                format!("{} · version {version}", address_only(&link.address)),
                base,
            ),
            line(String::new(), base),
            line("Son empreinte, qui permet de le reconnaître :".into(), base),
        ];
        for part in in_lines(fingerprint).split('\n') {
            lines.push(line(format!("    {part}"), base.fg(self.theme.accent)));
        }
        lines.push(line(String::new(), base));
        lines.push(line(
            "Le lien complet contient l'adresse et l'empreinte : qui l'utilise est sûr d'arriver au bon endroit.".into(),
            base.fg(self.theme.dim),
        ));
        let link = link.address.link();
        self.open_page(Page {
            title: "Identité du serveur".into(),
            lines,
            items: vec![super::command::MenuItem {
                key: 'c',
                label: "copier le lien".into(),
                command: Command::Copy(link, "Lien copié".into()),
            }],
            ..Page::default()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fingerprint_is_shown_in_even_lines() {
        let lines = in_lines(Fingerprint::of(b"x"));
        let widths: Vec<usize> = lines.lines().map(str::len).collect();
        assert!(
            widths.len() >= 4 && widths.iter().all(|w| *w == widths[0]),
            "{lines}"
        );
    }

    #[test]
    fn this_device_has_a_name_that_says_little() {
        assert!(!device_name().is_empty());
        assert!(device_name().chars().count() < 40);
    }
}
