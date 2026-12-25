//! Everything the user fills in: what each form asks, and what becomes of it.

use ova_net::ServerAddr;
use ova_proto::{
    ChannelKind, ClientMsg, ErrorCode, MessageTarget, OverrideTarget, Permissions, Role, Secret,
    ServerId, ServerMsg, UserProfile,
};
use ova_ui::{Form, THEME_NAMES};

use super::command::{permission_name, Command, FormKind, Question};
use super::dialog::{Dialog, Page};
use super::{App, Refusal};
use crate::config::{Notifications, IMAGE_MODES};

/// Lifetimes offered for an invitation, in seconds.
const LIFETIMES: [(&str, Option<u64>); 6] = [
    ("30 minutes", Some(1800)),
    ("6 heures", Some(6 * 3600)),
    ("1 jour", Some(86_400)),
    ("7 jours", Some(7 * 86_400)),
    ("30 jours", Some(30 * 86_400)),
    ("sans fin", None),
];

/// Uses offered for an invitation.
const USES: [(&str, Option<u32>); 5] = [
    ("1 personne", Some(1)),
    ("5 personnes", Some(5)),
    ("25 personnes", Some(25)),
    ("100 personnes", Some(100)),
    ("sans limite", None),
];

/// Colours offered for a role.
const COLORS: [(&str, u32); 12] = [
    ("aucune", 0),
    ("rouge", 0xe7_4c_3c),
    ("orange", 0xe6_7e_22),
    ("jaune", 0xf1_c4_0f),
    ("vert", 0x2e_cc_71),
    ("turquoise", 0x1a_bc_9c),
    ("bleu", 0x34_98_db),
    ("indigo", 0x6c_7a_f0),
    ("violet", 0x9b_59_b6),
    ("rose", 0xe9_1e_8f),
    ("brun", 0xa1_6a_42),
    ("gris", 0x95_a5_a6),
];

/// Permissions that only make sense for a whole server.
const SERVER_WIDE: Permissions = Permissions(
    Permissions::KICK_MEMBERS.0
        | Permissions::BAN_MEMBERS.0
        | Permissions::MANAGE_SERVER.0
        | Permissions::ADMINISTRATOR.0,
);

/// What to do of people once found, for this form.
type Found = Box<dyn FnOnce(&mut App, u64, Vec<UserProfile>)>;

const NOTIFICATIONS: [(&str, Notifications); 3] = [
    ("bureau et cloche", Notifications::Bureau),
    ("cloche seulement", Notifications::Cloche),
    ("aucune", Notifications::Aucune),
];

fn secret(form: &Form, name: &str) -> Secret {
    form.value(name).to_string().into()
}

fn line(form: &Form, name: &str) -> String {
    form.value(name).trim().to_string()
}

/// Handles as people write them: `@Bob` is `bob`.
fn handles(text: &str) -> Vec<String> {
    text.split([',', ' ', ';'])
        .map(|h| h.trim().trim_start_matches('@').to_lowercase())
        .filter(|h| !h.is_empty())
        .collect()
}

impl App {
    /// Open a form.
    pub(super) fn open_form(&mut self, kind: FormKind) {
        self.open_form_to_fill(kind);
    }

    /// Open a form, there to be changed at once. Returns its number: it may not be the
    /// one on top.
    pub(super) fn open_form_to_fill(&mut self, kind: FormKind) -> (u64, Option<&mut Form>) {
        let form = self.build(&kind);
        let id = self.push(Dialog::Form(kind, form));
        let form = self.layer(id).and_then(|dialog| match dialog {
            Dialog::Form(_, form) => Some(form),
            _ => None,
        });
        (id, form)
    }

    /// Ask something before going on.
    pub(super) fn question(&mut self, q: Question) {
        self.open_form(FormKind::Question(Box::new(q)));
    }

    fn build(&self, kind: &FormKind) -> Form {
        let plain = self.theme.on_panel();
        let dim = plain.fg(self.theme.dim);
        let name = |s: &ServerId| {
            let guild = self.model.guild(*s);
            guild.map_or_else(String::new, |g| g.summary.name.clone())
        };
        let here = self.link.as_ref().map(|l| l.name());
        let here = here.unwrap_or_default();
        match kind {
            FormKind::AddServer(address) => Form::new("Autre serveur")
                .note("L'adresse, ou le lien complet que donne la personne qui tient le serveur.", dim)
                .text("adresse", "Adresse", address, 400)
                .hint("exemple.fr:24454 ou ova://…")
                .button("Se connecter"),
            FormKind::Login => {
                let known = self.link.as_ref().and_then(|l| self.state.find(&l.address));
                let email = known.map_or("", |k| k.email.as_str());
                let mut form = Form::new(format!("Connexion à {here}"))
                    .text("email", "Adresse e-mail", email, 254)
                    .hint("vous@exemple.fr")
                    .secret("passe", "Mot de passe")
                    .button("Se connecter")
                    .button("Créer un compte")
                    .button("Mot de passe oublié");
                if !email.is_empty() {
                    form.focus_on("passe");
                }
                form
            }
            FormKind::Register => Form::new(format!("Créer un compte sur {here}"))
                .text("email", "Adresse e-mail", "", 254)
                .hint("vous@exemple.fr")
                .text("nom", "Nom affiché", "", 40)
                .hint("comme vous voulez qu'on vous appelle")
                .text("pseudo", "Identifiant unique", "", 32)
                .hint("minuscules, chiffres et _ : pour vous trouver")
                .secret("passe", "Mot de passe")
                .hint("8 caractères au moins")
                .secret("encore", "Le même, encore une fois")
                .button("Créer le compte")
                .button("J'ai déjà un compte"),
            FormKind::VerifyEmail(email) => Form::new("Vérifier votre adresse")
                .note(format!("Un code a été envoyé à {email}. Il est valable 30 minutes."), plain)
                .text("code", "Code reçu", "", 40)
                .button("Vérifier")
                .button("Renvoyer un code"),
            FormKind::Forgot => {
                let known = self.link.as_ref().and_then(|l| self.state.find(&l.address));
                Form::new("Mot de passe oublié")
                    .note("Un code vous sera envoyé pour en choisir un autre.", plain)
                    .text("email", "Adresse e-mail", known.map_or("", |k| &k.email), 254)
                    .button("Envoyer le code")
            }
            FormKind::Reset(email) => Form::new("Nouveau mot de passe")
                .note(format!("Si {email} a un compte ici, un code vient d'y être envoyé."), plain)
                .text("code", "Code reçu", "", 40)
                .secret("passe", "Nouveau mot de passe")
                .hint("8 caractères au moins")
                .secret("encore", "Le même, encore une fois")
                .button("Changer le mot de passe"),
            FormKind::Totp => Form::new("Validation en deux étapes")
                .note("Le code à 6 chiffres de votre application, ou un code de secours.", plain)
                .text("code", "Code", "", 40)
                .button("Continuer"),

            FormKind::NewDm => Form::new("Écrire à quelqu'un")
                .text("qui", "Son identifiant", "", 40)
                .hint("bob")
                .button("Ouvrir la conversation"),
            FormKind::NewGroup => Form::new("Créer un groupe")
                .text("qui", "Identifiants, séparés par des virgules", "", 900)
                .hint("bob, carole, david")
                .text("nom", "Nom du groupe (facultatif)", "", 40)
                .button("Créer"),
            FormKind::RenameGroup(d) => {
                let current = self.model.dm(*d).and_then(|d| d.name.clone());
                Form::new("Renommer le groupe")
                    .text("nom", "Nom", &current.unwrap_or_default(), 40)
                    .hint("laisser vide pour les noms des membres")
                    .button("Renommer")
            }
            FormKind::AddToGroup(_) => Form::new("Ajouter quelqu'un au groupe")
                .text("qui", "Son identifiant", "", 40)
                .hint("bob")
                .button("Ajouter"),

            FormKind::NewServer => Form::new("Créer un serveur")
                .text("nom", "Nom", "", 60)
                .hint("Les copains")
                .button("Créer"),
            FormKind::JoinServer => Form::new("Rejoindre un serveur")
                .text("code", "Code d'invitation", "", 60)
                .hint("XXXX-XXXX-XXXX-XXXX")
                .button("Rejoindre"),
            FormKind::RenameServer(s) => Form::new("Renommer le serveur")
                .text("nom", "Nom", &name(s), 60)
                .button("Renommer"),
            FormKind::DeleteServer(s) => Form::new("Supprimer le serveur")
                .note(
                    format!(
                        "« {} », ses salons et tous leurs messages disparaîtront pour tout le monde, définitivement.",
                        name(s)
                    ),
                    plain.fg(self.theme.error),
                )
                .text("nom", "Son nom, pour confirmer", "", 60)
                .button("Supprimer définitivement"),
            FormKind::Invite(s) => Form::new(format!("Inviter sur {}", name(s)))
                .choice("duree", "Valable", LIFETIMES.map(|l| l.0), 3)
                .choice("usages", "Pour", USES.map(|u| u.0), 4)
                .button("Créer l'invitation"),
            FormKind::NewChannel(_) => Form::new("Nouveau salon")
                .text("nom", "Nom", "", 60)
                .choice("genre", "Genre", ["texte", "vocal"], 0)
                .text("sujet", "Sujet (facultatif)", "", 300)
                .button("Créer"),
            FormKind::EditChannel(c) => {
                let channel = self.model.channel(*c);
                Form::new("Modifier le salon")
                    .text("nom", "Nom", channel.map_or("", |c| &c.name), 60)
                    .text("sujet", "Sujet", channel.map_or("", |c| &c.topic), 300)
                    .button("Enregistrer")
            }
            FormKind::NewRole(s) => self.role_form(*s, None),
            FormKind::EditRole(s, r) => {
                let role = self.model.details(*s).and_then(|d| d.role(*r));
                self.role_form(*s, role)
            }
            FormKind::Override(channel, target, allow, deny) => {
                self.override_form(*channel, *target, *allow, *deny)
            }
            FormKind::Nickname(s, user) => {
                let member = self.model.details(*s).and_then(|d| d.member(*user));
                let nickname = member.and_then(|m| m.nickname.clone()).unwrap_or_default();
                let hint = member.map_or("", |m| m.user.display_name.as_str());
                Form::new(format!("Pseudo sur {}", name(s)))
                    .text("nom", "Pseudo", &nickname, 40)
                    .hint(hint)
                    .button("Enregistrer")
            }
            FormKind::Ban(s, user) => {
                let who = self.model.name_of(*user, Some(*s));
                Form::new(format!("Bannir {who} ?"))
                    .note(
                        format!("{who} ne pourra plus revenir sur {}, même avec une invitation.", name(s)),
                        plain,
                    )
                    .text("raison", "Raison (facultatif)", "", 300)
                    .button("Bannir")
                    .button("Annuler")
            }

            FormKind::DisplayName => {
                let me = self.model.me.as_ref();
                Form::new("Nom affiché")
                    .text("nom", "Nom", me.map_or("", |u| &u.display_name), 40)
                    .button("Enregistrer")
            }
            FormKind::Password => Form::new("Changer de mot de passe")
                .secret("actuel", "Mot de passe actuel")
                .secret("passe", "Nouveau mot de passe")
                .hint("8 caractères au moins")
                .secret("encore", "Le même, encore une fois")
                .note("Vos autres appareils seront déconnectés.", dim)
                .button("Changer"),
            FormKind::TotpBegin => Form::new("Activer la validation en deux étapes")
                .note(
                    "À chaque connexion, il faudra en plus un code donné par une application comme Aegis, Google Authenticator ou 2FAS.",
                    plain,
                )
                .secret("passe", "Mot de passe")
                .button("Continuer"),
            FormKind::TotpConfirm => Form::new("Activer la validation en deux étapes")
                .text("code", "Le code que l'application affiche", "", 12)
                .hint("123456")
                .button("Activer"),
            FormKind::TotpDisable => Form::new("Désactiver la validation en deux étapes")
                .secret("passe", "Mot de passe")
                .text("code", "Code de l'application, ou de secours", "", 40)
                .button("Désactiver"),

            FormKind::Settings => self.settings_form(),
            FormKind::Sound(devices) => self.sound_form(devices),
            FormKind::Volume(user) => self.volume_form(*user),
            FormKind::Question(q) => {
                let style = if q.danger { plain.fg(self.theme.warn) } else { plain };
                // A new version will still be there.
                let later = matches!(q.then, Command::Install | Command::Restart);
                let mut form = Form::new(q.title.clone())
                    .note(&q.text, style)
                    .button(&q.yes)
                    .button(if later { "Plus tard" } else { "Annuler" });
                if q.danger {
                    // Enter pressed once too often must not do harm.
                    form.focus_on_button(1);
                }
                form
            }
        }
    }

    fn role_form(&self, s: ServerId, role: Option<&Role>) -> Form {
        let title = role.map_or("Nouveau rôle".into(), |r| format!("Rôle {}", r.name));
        let everyone = role.is_some_and(|r| r.position == 0);
        let mut form = Form::new(title);
        if everyone {
            let note = "Ce que tout le monde peut faire sur ce serveur.";
            form = form.note(note, self.theme.on_panel());
        } else {
            let color = role.map_or(0, |r| r.color);
            let mut colors: Vec<String> = COLORS.iter().map(|(n, _)| (*n).into()).collect();
            let known = COLORS.iter().position(|(_, c)| *c == color);
            let selected = known.unwrap_or(colors.len());
            if known.is_none() {
                colors.push(format!("#{color:06x}"));
            }
            form = form
                .text("nom", "Nom", role.map_or("", |r| &r.name), 60)
                .choice("couleur", "Couleur", colors, selected);
        }
        let has = role.map_or(Permissions::empty(), |r| r.permissions);
        let mine = self
            .model
            .details(s)
            .map_or(Permissions::empty(), |d| d.permissions);
        for (p, id) in Permissions::named() {
            // One cannot give what one does not have.
            if mine.allows(*p) {
                form = form.toggle(id, permission_name(*p), has.contains(*p));
            }
        }
        form.button("Enregistrer")
    }

    fn override_form(
        &self,
        channel: u64,
        target: OverrideTarget,
        allow: Permissions,
        deny: Permissions,
    ) -> Form {
        let place = MessageTarget::Channel(channel);
        let server = self.model.server_of(place);
        let who = match target {
            OverrideTarget::Member(user) => self.model.name_of(user, server),
            OverrideTarget::Role(role) => server
                .and_then(|s| self.model.details(s)?.role(role))
                .map_or_else(|| "ce rôle".into(), |r| r.name.clone()),
        };
        let mut form = Form::new(format!("{who} dans {}", self.model.title(place)));
        let mine = self.model.permissions_in(place);
        for (p, id) in Permissions::named() {
            if SERVER_WIDE.contains(*p) || !mine.allows(*p) {
                continue;
            }
            let selected = match (allow.contains(*p), deny.contains(*p)) {
                (true, _) => 1,
                (_, true) => 2,
                _ => 0,
            };
            let choices = ["comme ailleurs", "oui", "non"];
            form = form.choice(id, permission_name(*p), choices, selected);
        }
        form.button("Enregistrer")
    }

    fn settings_form(&self) -> Form {
        let c = &self.config;
        let theme = ova_ui::Theme::by_name(&c.theme);
        let themes = THEME_NAMES.iter().map(|n| ova_ui::Theme::by_name(n));
        let theme = themes.into_iter().position(|t| t == theme).unwrap_or(0);
        let image = |(name, _): &(&str, _)| *name == c.images;
        let notification = |(_, n): &(&str, Notifications)| *n == c.notifications;
        Form::new("Réglages")
            .choice("theme", "Thème", THEME_NAMES.iter().copied(), theme)
            .choice(
                "images",
                "Images",
                IMAGE_MODES.iter().map(|(n, _)| *n),
                IMAGE_MODES.iter().position(image).unwrap_or(0),
            )
            .toggle(
                "apercus",
                "Montrer les images dans les conversations",
                c.previews,
            )
            .choice(
                "notifications",
                "Notifications",
                NOTIFICATIONS.map(|n| n.0),
                NOTIFICATIONS.iter().position(notification).unwrap_or(0),
            )
            .toggle(
                "texte",
                "Y montrer le début des messages",
                c.notification_text,
            )
            .toggle(
                "versions",
                "Dire quand une nouvelle version d'Ova paraît",
                c.updates,
            )
            .text("dossier", "Dossier des fichiers reçus", &c.downloads, 400)
            .hint(&crate::config::short_path(&self.paths.downloads))
            .button("Enregistrer")
            .button("Son…")
            .button("Touches…")
    }

    /// Something failed: say it in the form that asked, or beside.
    pub(super) fn refuse(&mut self, id: u64, refusal: Refusal) {
        match self.layer(id) {
            Some(Dialog::Form(_, form)) => {
                form.busy = false;
                form.error = Some(super::sentence(&refusal.text));
                // Where the mistake is.
                match refusal.code {
                    Some(ErrorCode::HandleTaken) => form.focus_on("pseudo"),
                    Some(ErrorCode::EmailTaken) => form.focus_on("email"),
                    Some(ErrorCode::InvalidCode | ErrorCode::InvalidTotp) => form.focus_on("code"),
                    Some(ErrorCode::BadCredentials) if form.has("actuel") => {
                        form.focus_on("actuel");
                    }
                    Some(ErrorCode::BadCredentials) => form.focus_on("passe"),
                    _ => {}
                }
            }
            _ => self.complain(refusal.text),
        }
    }

    /// Send what a form asks for. If accepted the form closes, then `done`; if
    /// not, it says why.
    fn ask_for(
        &mut self,
        id: u64,
        form: &mut Form,
        msg: ClientMsg,
        done: impl FnOnce(&mut App, ServerMsg) + 'static,
    ) -> bool {
        form.busy = true;
        form.error = None;
        // The form is out of the pile while its key is handled: an answer that
        // comes at once must find it there.
        self.after_key.push(Box::new(move |app| {
            app.ask(msg, move |app, answer| match answer {
                Ok(reply) => {
                    app.close(id);
                    done(app, reply);
                    app.dialog_closed();
                }
                Err(refusal) => app.refuse(id, refusal),
            });
        }));
        true
    }

    /// The same, to say `text` once done.
    fn order_from(&mut self, id: u64, form: &mut Form, msg: ClientMsg, text: &str) -> bool {
        let text = text.to_string();
        self.ask_for(id, form, msg, move |app, _| {
            if !text.is_empty() {
                app.say(text);
            }
            app.refresh_lists();
        })
    }

    /// Give up on a form.
    pub(super) fn form_cancelled(&mut self, kind: &FormKind) {
        match kind {
            // These are where one comes from, not something to go back to.
            FormKind::Login => self.leave_server(),
            FormKind::Register
            | FormKind::Forgot
            | FormKind::Reset(_)
            | FormKind::VerifyEmail(_)
            | FormKind::Totp
                if self.model.me.is_none() && self.layers.is_empty() =>
            {
                self.open_form(FormKind::Login);
            }
            FormKind::Volume(user) => {
                if let Some(call) = &self.call {
                    call.live.set_volume_of(*user, self.volume_of(*user));
                }
            }
            _ => {}
        }
    }

    /// A form was filled in. Returns whether it stays open.
    pub(super) fn submit(
        &mut self,
        id: u64,
        kind: &FormKind,
        form: &mut Form,
        button: usize,
    ) -> bool {
        let mistake = |form: &mut Form, text: &str| {
            form.error = Some(text.into());
            true
        };
        // The same new password twice.
        let twice = |form: &Form| form.value("passe") == form.value("encore");
        const DIFFERENT: &str = "Les deux mots de passe ne sont pas les mêmes.";

        match kind {
            FormKind::AddServer(_) => match form.value("adresse").parse::<ServerAddr>() {
                Ok(address) => {
                    self.go_to(address);
                    false
                }
                Err(e) => mistake(form, &super::net::explain(&e)),
            },
            FormKind::Login => match button {
                0 => self.log_in(id, form),
                1 => {
                    self.open_form(FormKind::Register);
                    false
                }
                _ => {
                    self.open_form(FormKind::Forgot);
                    false
                }
            },
            FormKind::Register if button == 0 => {
                if !twice(form) {
                    return mistake(form, DIFFERENT);
                }
                self.register(id, form)
            }
            FormKind::Register => {
                self.open_form(FormKind::Login);
                false
            }
            FormKind::VerifyEmail(email) if button == 0 => {
                let msg = ClientMsg::VerifyEmail {
                    email: email.clone(),
                    code: line(form, "code").into(),
                };
                self.ask_for(id, form, msg, |app, _| {
                    app.log_in_again("Adresse vérifiée.");
                })
            }
            FormKind::VerifyEmail(email) => {
                let msg = ClientMsg::ResendVerification {
                    email: email.clone(),
                };
                self.ask(msg, |app, answer| match answer {
                    Ok(_) => app.say("Un nouveau code a été envoyé."),
                    Err(e) => app.complain(e.text),
                });
                true
            }
            FormKind::Forgot => {
                let email = line(form, "email");
                if !email.contains('@') {
                    return mistake(form, "Il manque votre adresse e-mail.");
                }
                let msg = ClientMsg::RequestPasswordReset {
                    email: email.clone(),
                };
                self.ask_for(id, form, msg, |app, _| {
                    app.open_form(FormKind::Reset(email));
                })
            }
            FormKind::Reset(email) => {
                if !twice(form) {
                    return mistake(form, DIFFERENT);
                }
                self.credentials = Some((email.clone(), secret(form, "passe")));
                let msg = ClientMsg::ResetPassword {
                    email: email.clone(),
                    code: line(form, "code").into(),
                    new_password: secret(form, "passe"),
                };
                self.ask_for(id, form, msg, |app, _| {
                    app.log_in_again("Mot de passe changé.");
                })
            }
            FormKind::Totp => {
                let msg = ClientMsg::TotpVerify {
                    code: line(form, "code").into(),
                };
                self.ask_for(id, form, msg, App::logged_in)
            }

            FormKind::NewDm => {
                let Some(handle) = handles(form.value("qui")).into_iter().next() else {
                    return mistake(form, "Il manque l'identifiant de la personne.");
                };
                self.find_people(id, form, vec![handle], |app, id, people| {
                    let user = people[0].id;
                    app.ask(
                        ClientMsg::OpenDm { user },
                        move |app, answer| match answer {
                            Ok(ServerMsg::DmOpened { dm }) => {
                                app.close(id);
                                app.open(MessageTarget::Dm(dm.id));
                            }
                            Ok(_) => {}
                            Err(e) => app.refuse(id, e),
                        },
                    );
                })
            }
            FormKind::NewGroup => {
                let who = handles(form.value("qui"));
                if who.is_empty() {
                    return mistake(form, "Il manque les identifiants des personnes.");
                }
                let name = Some(line(form, "nom")).filter(|n| !n.is_empty());
                self.find_people(id, form, who, |app, id, people| {
                    let msg = ClientMsg::CreateGroup {
                        name,
                        members: people.iter().map(|p| p.id).collect(),
                    };
                    app.ask(msg, move |app, answer| match answer {
                        Ok(ServerMsg::DmOpened { dm }) => {
                            app.close(id);
                            app.open(MessageTarget::Dm(dm.id));
                        }
                        Ok(_) => {}
                        Err(e) => app.refuse(id, e),
                    });
                })
            }
            FormKind::RenameGroup(dm) => {
                let msg = ClientMsg::RenameGroup {
                    dm: *dm,
                    name: Some(line(form, "nom")).filter(|n| !n.is_empty()),
                };
                self.order_from(id, form, msg, "")
            }
            FormKind::AddToGroup(dm) => {
                let dm = *dm;
                let Some(handle) = handles(form.value("qui")).into_iter().next() else {
                    return mistake(form, "Il manque l'identifiant de la personne.");
                };
                self.find_people(id, form, vec![handle], move |app, id, people| {
                    let who = people[0].display_name.clone();
                    let msg = ClientMsg::AddToGroup {
                        dm,
                        user: people[0].id,
                    };
                    app.ask(msg, move |app, answer| match answer {
                        Ok(_) => {
                            app.close(id);
                            app.say(format!("{who} est dans le groupe"));
                        }
                        Err(e) => app.refuse(id, e),
                    });
                })
            }

            FormKind::NewServer => {
                let msg = ClientMsg::CreateServer {
                    name: line(form, "nom"),
                };
                self.ask_for(id, form, msg, |app, reply| {
                    if let ServerMsg::ServerCreated { server } = reply {
                        app.arrived(server.id);
                    }
                })
            }
            FormKind::JoinServer => {
                let msg = ClientMsg::JoinInvite {
                    code: line(form, "code"),
                };
                self.ask_for(id, form, msg, |app, reply| {
                    if let ServerMsg::JoinedServer { server } = reply {
                        app.say(format!("Bienvenue sur {}", server.name));
                        app.arrived(server.id);
                    }
                })
            }
            FormKind::RenameServer(server) => {
                let msg = ClientMsg::RenameServer {
                    server: *server,
                    name: line(form, "nom"),
                };
                self.order_from(id, form, msg, "Serveur renommé")
            }
            FormKind::DeleteServer(server) => {
                let guild = self.model.guild(*server);
                let name = guild.map(|g| g.summary.name.clone()).unwrap_or_default();
                if line(form, "nom") != name {
                    return mistake(form, "Ce n'est pas le nom du serveur.");
                }
                let msg = ClientMsg::DeleteServer { server: *server };
                self.order_from(id, form, msg, &format!("« {name} » n'existe plus"))
            }
            FormKind::Invite(server) => {
                let msg = ClientMsg::CreateInvite {
                    server: *server,
                    expires_in_secs: LIFETIMES[form.selected("duree")].1,
                    max_uses: USES[form.selected("usages")].1,
                };
                self.ask_for(id, form, msg, |app, reply| {
                    if let ServerMsg::InviteCreated { code, .. } = reply {
                        app.show_invite(&code);
                        app.refresh_lists();
                    }
                })
            }
            FormKind::NewChannel(server) => {
                let kind = if form.selected("genre") == 1 {
                    ChannelKind::Voice
                } else {
                    ChannelKind::Text
                };
                let msg = ClientMsg::CreateChannel {
                    server: *server,
                    kind,
                    name: line(form, "nom"),
                    topic: line(form, "sujet"),
                };
                let text = format!("Salon « {} » créé", line(form, "nom"));
                self.order_from(id, form, msg, &text)
            }
            FormKind::EditChannel(channel) => {
                let position = self.model.channel(*channel).map_or(0, |c| c.position);
                let msg = ClientMsg::UpdateChannel {
                    channel: *channel,
                    name: line(form, "nom"),
                    topic: line(form, "sujet"),
                    position,
                };
                self.order_from(id, form, msg, "Salon modifié")
            }
            FormKind::NewRole(server) => {
                let msg = ClientMsg::CreateRole {
                    server: *server,
                    name: line(form, "nom"),
                    color: COLORS.get(form.selected("couleur")).map_or(0, |c| c.1),
                    permissions: chosen(form, Permissions::empty()),
                };
                self.order_from(id, form, msg, "Rôle créé")
            }
            FormKind::EditRole(server, role) => {
                let details = self.model.details(*server);
                let Some(role) = details.and_then(|d| d.role(*role)).cloned() else {
                    return mistake(form, "Ce rôle n'existe plus.");
                };
                let everyone = role.position == 0;
                let color = COLORS.get(form.selected("couleur"));
                let msg = ClientMsg::UpdateRole {
                    role: role.id,
                    name: if everyone {
                        role.name
                    } else {
                        line(form, "nom")
                    },
                    color: if everyone {
                        role.color
                    } else {
                        color.map_or(role.color, |c| c.1)
                    },
                    permissions: chosen(form, role.permissions),
                    position: role.position,
                };
                self.order_from(id, form, msg, "Rôle modifié")
            }
            FormKind::Override(channel, target, allow, deny) => {
                let (mut allow, mut deny) = (*allow, *deny);
                for (p, name) in Permissions::named().iter().filter(|(_, n)| form.has(n)) {
                    let choice = form.selected(name);
                    allow = allow.difference(*p);
                    deny = deny.difference(*p);
                    match choice {
                        1 => allow.insert(*p),
                        2 => deny.insert(*p),
                        _ => {}
                    }
                }
                let (channel, target) = (*channel, *target);
                let msg = if allow == Permissions::empty() && deny == Permissions::empty() {
                    ClientMsg::ClearChannelPermissions { channel, target }
                } else {
                    ClientMsg::SetChannelPermissions {
                        channel,
                        target,
                        allow,
                        deny,
                    }
                };
                self.order_from(id, form, msg, "Droits enregistrés")
            }
            FormKind::Nickname(server, member) => {
                let msg = ClientMsg::SetNickname {
                    server: *server,
                    member: *member,
                    nickname: Some(line(form, "nom")).filter(|n| !n.is_empty()),
                };
                self.order_from(id, form, msg, "Pseudo enregistré")
            }
            FormKind::Ban(server, member) if button == 0 => {
                let who = self.model.name_of(*member, Some(*server));
                let msg = ClientMsg::BanMember {
                    server: *server,
                    member: *member,
                    reason: line(form, "raison"),
                };
                self.order_from(id, form, msg, &format!("{who} a été banni·e"))
            }
            FormKind::Ban(..) => false,

            FormKind::DisplayName => {
                let display_name = line(form, "nom");
                let msg = ClientMsg::UpdateProfile {
                    display_name: display_name.clone(),
                };
                self.ask_for(id, form, msg, move |app, _| {
                    if let Some(me) = app.model.me.clone() {
                        let user = UserProfile { display_name, ..me };
                        app.take_in(ServerMsg::UserUpdated { user });
                    }
                    app.say("Nom enregistré");
                })
            }
            FormKind::Password => {
                if !twice(form) {
                    return mistake(form, DIFFERENT);
                }
                let msg = ClientMsg::ChangePassword {
                    current: secret(form, "actuel"),
                    new_password: secret(form, "passe"),
                };
                self.order_from(
                    id,
                    form,
                    msg,
                    "Mot de passe changé, autres appareils déconnectés",
                )
            }
            FormKind::TotpBegin => {
                let msg = ClientMsg::TotpEnrollBegin {
                    password: secret(form, "passe"),
                };
                self.ask_for(id, form, msg, |app, reply| {
                    if let ServerMsg::TotpEnrollChallenge { secret_b32, uri } = reply {
                        app.show_totp_secret(secret_b32.expose(), uri.expose());
                    }
                })
            }
            FormKind::TotpConfirm => {
                let msg = ClientMsg::TotpEnrollConfirm {
                    code: line(form, "code").replace(' ', "").into(),
                };
                self.ask_for(id, form, msg, |app, reply| {
                    if let ServerMsg::TotpEnrolled { recovery_codes } = reply {
                        app.model.totp_enabled = true;
                        app.show_recovery_codes(&recovery_codes);
                    }
                })
            }
            FormKind::TotpDisable => {
                let msg = ClientMsg::TotpDisable {
                    password: secret(form, "passe"),
                    code: line(form, "code").into(),
                };
                self.ask_for(id, form, msg, |app, _| {
                    app.model.totp_enabled = false;
                    app.say("Validation en deux étapes désactivée");
                })
            }

            FormKind::Settings if button == 0 => self.save_settings(form),
            FormKind::Settings => {
                self.run(if button == 1 {
                    Command::Sound
                } else {
                    Command::Browse(super::command::BrowseKind::Keys)
                });
                true
            }
            FormKind::Sound(devices) if button == 0 => self.save_sound(form, devices),
            FormKind::Sound(devices) => {
                self.toggle_trial(form, devices);
                true
            }
            FormKind::Volume(user) => {
                self.save_volume(*user, form);
                false
            }
            FormKind::Question(q) => {
                if button == 0 {
                    self.run(q.then.clone());
                }
                false
            }
        }
    }

    /// Find people by handle, all of them, then go on.
    fn find_people(
        &mut self,
        id: u64,
        form: &mut Form,
        handles: Vec<String>,
        then: impl FnOnce(&mut App, u64, Vec<UserProfile>) + 'static,
    ) -> bool {
        form.busy = true;
        form.error = None;
        let search = move |app: &mut App| app.find_next(id, handles, Vec::new(), Box::new(then));
        self.after_key.push(Box::new(search));
        true
    }

    fn find_next(
        &mut self,
        id: u64,
        mut left: Vec<String>,
        mut found: Vec<UserProfile>,
        then: Found,
    ) {
        if left.is_empty() {
            return then(self, id, found);
        }
        let handle = left.remove(0);
        let msg = ClientMsg::SearchUser {
            handle: handle.clone(),
        };
        self.ask(msg, move |app, answer| match answer {
            Ok(ServerMsg::UserFound { user }) => {
                found.push(user);
                app.find_next(id, left, found, then);
            }
            Ok(_) => app.refuse(
                id,
                Refusal::saying(format!("Personne ne s'appelle @{handle} ici.")),
            ),
            Err(e) => app.refuse(id, e),
        });
    }

    fn log_in(&mut self, id: u64, form: &mut Form) -> bool {
        let email = line(form, "email");
        let password = secret(form, "passe");
        self.credentials = Some((email.clone(), password.clone()));
        let msg = ClientMsg::Login {
            email,
            password,
            device: super::net::device_name(),
        };
        form.busy = true;
        form.error = None;
        self.after_key.push(Box::new(move |app| {
            app.ask(msg, move |app, answer| app.login_answer(id, answer));
        }));
        true
    }

    /// Log in with what was typed for something else: creating the account, or
    /// changing the password.
    fn log_in_again(&mut self, news: &str) {
        self.say(news);
        let credentials = self.credentials.clone();
        let (id, form) = self.open_form_to_fill(FormKind::Login);
        let Some((email, password)) = credentials else {
            return;
        };
        if let Some(form) = form {
            form.set_value("email", &email);
            form.set_value("passe", password.expose());
            form.busy = true;
        }
        let msg = ClientMsg::Login {
            email,
            password,
            device: super::net::device_name(),
        };
        self.ask(msg, move |app, answer| app.login_answer(id, answer));
    }

    fn login_answer(&mut self, id: u64, answer: Result<ServerMsg, Refusal>) {
        match answer {
            Ok(ServerMsg::TotpRequired) => {
                self.close(id);
                self.open_form(FormKind::Totp);
            }
            Ok(reply) => {
                self.close(id);
                self.logged_in(reply);
            }
            Err(e) if e.code == Some(ErrorCode::Unverified) => {
                let email = self.credentials.as_ref().map(|(email, _)| email.clone());
                self.close(id);
                self.open_form(FormKind::VerifyEmail(email.unwrap_or_default()));
            }
            Err(e) => self.refuse(id, e),
        }
    }

    fn register(&mut self, id: u64, form: &mut Form) -> bool {
        let email = line(form, "email");
        self.credentials = Some((email.clone(), secret(form, "passe")));
        let msg = ClientMsg::Register {
            email: email.clone(),
            handle: line(form, "pseudo").trim_start_matches('@').to_lowercase(),
            display_name: line(form, "nom"),
            password: secret(form, "passe"),
        };
        self.ask_for(id, form, msg, move |app, reply| match reply {
            ServerMsg::Registered {
                needs_email_verification: true,
            } => app.open_form(FormKind::VerifyEmail(email)),
            _ => app.log_in_again("Compte créé."),
        })
    }

    fn show_invite(&mut self, code: &str) {
        let base = self.theme.on_panel();
        let link = self
            .link
            .as_ref()
            .map(|l| l.address.link())
            .unwrap_or_default();
        let text = format!("Rejoins-moi sur Ova.\nServeur : {link}\nInvitation : {code}");
        let line = |t: String, style| ova_ui::Line::new().with(t, style);
        self.open_page(Page {
            title: "Invitation".into(),
            lines: vec![
                line("Le code à donner :".into(), base),
                line(String::new(), base),
                line(format!("    {code}"), base.fg(self.theme.accent)),
                line(String::new(), base),
                line(
                    "À quelqu'un qui n'est pas encore sur ce serveur Ova, donnez le message complet : il contient aussi l'adresse, et de quoi vérifier son identité.".into(),
                    base.fg(self.theme.dim),
                ),
            ],
            items: vec![
                item('c', "copier le code", Command::Copy(code.into(), "Code copié".into())),
                item('m', "copier le message complet", Command::Copy(text, "Message copié".into())),
            ],
            ..Page::default()
        });
    }

    fn show_totp_secret(&mut self, secret: &str, uri: &str) {
        let base = self.theme.on_panel();
        let grouped: Vec<String> = secret
            .as_bytes()
            .chunks(4)
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .collect();
        let line = |t: String, style| ova_ui::Line::new().with(t, style);
        self.open_page(Page {
            title: "Ajouter Ova à votre application".into(),
            picture: super::qr(uri),
            lines: vec![
                line("Scannez ce code, ou recopiez cette clé :".into(), base),
                line(grouped.join(" "), base.fg(self.theme.accent)),
                line(
                    "(Le code n'apparaît que si la fenêtre est assez grande.)".into(),
                    base.fg(self.theme.dim),
                ),
            ],
            items: vec![item(
                'c',
                "copier la clé",
                Command::Copy(secret.into(), "Clé copiée".into()),
            )],
            next: Some(Command::Form(FormKind::TotpConfirm)),
            ..Page::default()
        });
    }

    fn show_recovery_codes(&mut self, codes: &[Secret]) {
        let base = self.theme.on_panel();
        let line = |t: String, style| ova_ui::Line::new().with(t, style);
        let mut lines = vec![
            line(
                "C'est activé. Notez ces codes de secours et gardez-les ailleurs que sur votre téléphone : chacun remplace une fois l'application, et ils ne seront plus jamais montrés.".into(),
                base,
            ),
            line(String::new(), base),
        ];
        for pair in codes.chunks(2) {
            let pair: Vec<&str> = pair.iter().map(Secret::expose).collect();
            lines.push(line(
                format!("    {}", pair.join("      ")),
                base.fg(self.theme.accent),
            ));
        }
        let all: Vec<&str> = codes.iter().map(Secret::expose).collect();
        self.open_page(Page {
            title: "Codes de secours".into(),
            lines,
            items: vec![item(
                'c',
                "copier",
                Command::Copy(all.join("\n"), "Codes copiés".into()),
            )],
            ..Page::default()
        });
    }

    fn save_settings(&mut self, form: &mut Form) -> bool {
        let mut c = self.config.clone();
        c.theme = THEME_NAMES[form.selected("theme")].into();
        c.images = IMAGE_MODES[form.selected("images")].0.into();
        c.previews = form.is_on("apercus");
        c.notifications = NOTIFICATIONS[form.selected("notifications")].1;
        c.notification_text = form.is_on("texte");
        c.updates = form.is_on("versions");
        c.downloads = line(form, "dossier");
        if !c.downloads.is_empty() && !crate::config::expand_home(&c.downloads).is_dir() {
            form.error = Some("Ce dossier n'existe pas.".into());
            form.focus_on("dossier");
            return true;
        }
        if let Err(e) = self.set_config(c) {
            form.error = Some(e);
            return true;
        }
        self.say("Réglages enregistrés");
        false
    }
}

fn item(key: char, label: &str, command: Command) -> super::command::MenuItem {
    super::command::MenuItem {
        key,
        label: label.into(),
        command,
    }
}

/// The permissions ticked, and those of `before` that were not offered.
fn chosen(form: &Form, before: Permissions) -> Permissions {
    let mut all = before;
    for (p, name) in Permissions::named().iter().filter(|(_, n)| form.has(n)) {
        all = all.difference(*p);
        if form.is_on(name) {
            all.insert(*p);
        }
    }
    all
}
