//! Registration, login, second factor, sessions.

mod common;

use common::{email_of, login, register, Conn, Harness, PASSWORD};
use ova_auth::totp;
use ova_net::CloseCode;
use ova_proto::{ClientMsg, ErrorCode, Secret, ServerMsg, SessionInfo};
use ova_server::mail::MailKind;

fn verify(handle: &str, code: &str) -> ClientMsg {
    ClientMsg::VerifyEmail {
        email: email_of(handle),
        code: code.to_string().into(),
    }
}

fn reset(handle: &str, code: &str, password: &str) -> ClientMsg {
    ClientMsg::ResetPassword {
        email: email_of(handle),
        code: code.to_string().into(),
        new_password: password.to_string().into(),
    }
}

fn resume(token: &str) -> ClientMsg {
    ClientMsg::ResumeSession {
        token: token.to_string().into(),
    }
}

fn now() -> u64 {
    u64::try_from(ova_server::now_ms() / 1000).unwrap()
}

#[tokio::test]
async fn an_account_is_activated_by_mail() {
    let h = Harness::with(|_| {}).await;
    let mut c = h.connect();
    let r = c.ask(register("alice")).await;
    let expected = ServerMsg::Registered {
        needs_email_verification: true,
    };
    assert_eq!(r, expected);
    c.refused(login("alice", PASSWORD), ErrorCode::Unverified)
        .await;
    // A wrong password does not reveal that the account awaits activation.
    c.refused(login("alice", "un mauvais mot"), ErrorCode::BadCredentials)
        .await;

    let code = h.code_for(&email_of("alice"), 1).await;
    c.refused(verify("alice", "AAAA-AAAA"), ErrorCode::InvalidCode)
        .await;
    let sloppy = format!(" {} ", code.to_lowercase().replace('-', ""));
    assert_eq!(
        c.ask(verify("alice", &sloppy)).await,
        ServerMsg::EmailVerified
    );
    c.refused(verify("alice", &code), ErrorCode::InvalidCode)
        .await; // only once
    c.login("alice", PASSWORD).await;
}

#[tokio::test]
async fn a_code_dies_after_a_few_wrong_guesses_and_can_be_sent_again() {
    let h = Harness::with(|_| {}).await;
    let mut c = h.connect();
    c.ask(register("alice")).await;
    let first = h.code_for(&email_of("alice"), 1).await;
    for _ in 0..5 {
        c.refused(verify("alice", "AAAA-AAAA"), ErrorCode::InvalidCode)
            .await;
    }
    c.refused(verify("alice", &first), ErrorCode::InvalidCode)
        .await;
    c.done(ClientMsg::ResendVerification {
        email: email_of("alice"),
    })
    .await;
    let second = h.code_for(&email_of("alice"), 2).await;
    assert_ne!(first, second);
    assert_eq!(
        c.ask(verify("alice", &second)).await,
        ServerMsg::EmailVerified
    );
}

#[tokio::test]
async fn nobody_learns_whether_an_address_is_registered() {
    let h = Harness::with(|_| {}).await;
    let mut c = h.connect();
    c.ask(register("alice")).await;
    let code = h.code_for(&email_of("alice"), 1).await;
    c.ask(verify("alice", &code)).await;

    // Registering again looks like success; the owner is told by mail.
    let again = ClientMsg::Register {
        email: " Alice@Example.com ".into(),
        handle: "autre".into(),
        display_name: String::new(),
        password: PASSWORD.to_string().into(),
    };
    let r = c.ask(again).await;
    assert!(matches!(r, ServerMsg::Registered { .. }), "{r:?}");
    let last = h.mail.sent_to(&email_of("alice")).pop();
    assert_eq!(last, Some(MailKind::AlreadyRegistered));

    // Unknown and known addresses get the same answers.
    for handle in ["alice", "personne"] {
        let email = email_of(handle);
        c.done(ClientMsg::RequestPasswordReset {
            email: email.clone(),
        })
        .await;
        c.done(ClientMsg::ResendVerification { email }).await;
        c.refused(login(handle, "au hasard !"), ErrorCode::BadCredentials)
            .await;
        c.refused(
            reset(handle, "AAAA-AAAA", "nouveau mot"),
            ErrorCode::InvalidCode,
        )
        .await;
    }
    h.code_for(&email_of("alice"), 3).await;
    assert!(h.mail.sent_to(&email_of("personne")).is_empty());
}

#[tokio::test]
async fn an_unfinished_registration_can_be_started_over() {
    let h = Harness::with(|_| {}).await;
    let mut c = h.connect();
    c.ask(register("alice")).await;
    // Same address, another handle and password: the first attempt is dropped.
    let msg = ClientMsg::Register {
        email: email_of("alice"),
        handle: "alicia".into(),
        display_name: String::new(),
        password: "encore un autre".to_string().into(),
    };
    c.ask(msg).await;
    let code = h.code_for(&email_of("alice"), 2).await;
    let mails = h.mail.sent_to(&email_of("alice"));
    let about = |handle: &str, m: &MailKind| matches!(m, MailKind::VerifyEmail { handle: h, .. } if h == handle);
    assert!(about("alice", &mails[0]) && about("alicia", &mails[1]));
    c.ask(verify("alice", &code)).await;
    c.login("alice", "encore un autre").await;
    // The handle first chosen is free again.
    let mut d = h.connect();
    let r = d
        .ask(ClientMsg::Register {
            email: "quelquun@example.com".into(),
            handle: "alice".into(),
            display_name: String::new(),
            password: PASSWORD.to_string().into(),
        })
        .await;
    assert!(matches!(r, ServerMsg::Registered { .. }));
}

#[tokio::test]
async fn registration_checks_what_it_is_given() {
    let h = Harness::new().await;
    h.user("alice").await;
    let mut c = h.connect();
    let msg = |email: &str, handle: &str, password: &str| ClientMsg::Register {
        email: email.into(),
        handle: handle.into(),
        display_name: String::new(),
        password: password.to_string().into(),
    };
    for (m, code) in [
        (msg("pas une adresse", "bob", PASSWORD), ErrorCode::Invalid),
        (msg("bob@example.com", "b", PASSWORD), ErrorCode::Invalid),
        (msg("bob@example.com", "bob", "court"), ErrorCode::Invalid),
        (
            msg("bob@example.com", "alice", PASSWORD),
            ErrorCode::HandleTaken,
        ),
        // Without verification there is no mail to tell the truth by.
        (
            msg(&email_of("alice"), "bob", PASSWORD),
            ErrorCode::EmailTaken,
        ),
    ] {
        c.refused(m, code).await;
    }
    let closed = Harness::with(|s| s.open_registration = false).await;
    closed
        .connect()
        .refused(register("alice"), ErrorCode::Disabled)
        .await;
}

#[tokio::test]
async fn a_forgotten_password_is_replaced_by_mail() {
    let h = Harness::new().await;
    let mut phone = h.user("alice").await;
    let old_token = phone.token.clone();
    let mut c = h.connect();
    c.done(ClientMsg::RequestPasswordReset {
        email: email_of("alice"),
    })
    .await;
    let code = h.code_for(&email_of("alice"), 1).await;
    // A refused password does not waste the code.
    c.refused(reset("alice", &code, "court"), ErrorCode::Invalid)
        .await;
    let r = c.ask(reset("alice", &code, "tout nouveau !")).await;
    assert_eq!(r, ServerMsg::PasswordChanged);
    c.refused(
        reset("alice", &code, "encore un autre"),
        ErrorCode::InvalidCode,
    )
    .await;

    // Whoever was connected no longer is.
    assert_eq!(phone.closing(), Some(CloseCode::SessionEnded));
    assert!(phone.events().contains(&ServerMsg::SessionEnded));
    c.refused(resume(&old_token), ErrorCode::BadCredentials)
        .await;
    c.refused(login("alice", PASSWORD), ErrorCode::BadCredentials)
        .await;
    c.login("alice", "tout nouveau !").await;
    let last = h.mail.sent_to(&email_of("alice")).pop();
    assert_eq!(last, Some(MailKind::PasswordChanged));
}

#[tokio::test]
async fn guessing_passwords_gets_slower_but_does_not_lock_the_owner_out() {
    let h = Harness::new().await;
    let mut owner = h.user("alice").await;
    owner.ask(ClientMsg::Logout).await;
    let mut thief = h.connect_from("203.0.113.9");
    let mut refusals = Vec::new();
    for i in 0..8 {
        match thief.ask(login("alice", &format!("essai {i}…"))).await {
            ServerMsg::Error { code, .. } => refusals.push(code),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(refusals[0], ErrorCode::BadCredentials);
    assert_eq!(refusals[7], ErrorCode::RateLimited);
    // Even the right password must wait from there…
    thief
        .refused(login("alice", PASSWORD), ErrorCode::RateLimited)
        .await;
    // …and a new connection changes nothing.
    h.connect_from("203.0.113.9")
        .refused(login("alice", PASSWORD), ErrorCode::RateLimited)
        .await;
    owner.login("alice", PASSWORD).await;
}

#[tokio::test]
async fn an_attack_from_everywhere_still_spares_the_owners_network() {
    let h = Harness::new().await;
    let mut owner = h.user("alice").await;
    owner.ask(ClientMsg::Logout).await;
    let mut last = None;
    for i in 0..60 {
        let mut c = h.connect_from(&format!("198.51.{}.7", i));
        last = Some(c.ask(login("alice", "au hasard !")).await);
    }
    let limited = |m: &ServerMsg| matches!(m, ServerMsg::Error { code, .. } if *code == ErrorCode::RateLimited);
    assert!(limited(&last.unwrap()), "the account defends itself");
    owner.login("alice", PASSWORD).await;
}

/// Enrol `c` in two-factor authentication. Returns the secret and the recovery
/// codes.
async fn enrol(c: &mut Conn) -> (String, Vec<Secret>) {
    let begin = ClientMsg::TotpEnrollBegin {
        password: PASSWORD.to_string().into(),
    };
    let ServerMsg::TotpEnrollChallenge { secret_b32, uri } = c.ask(begin).await else {
        panic!("no challenge");
    };
    assert!(uri.expose().starts_with("otpauth://totp/"));
    let secret = secret_b32.into_inner();
    let code = totp::code_at(&secret, now()).unwrap();
    match c
        .ask(ClientMsg::TotpEnrollConfirm { code: code.into() })
        .await
    {
        ServerMsg::TotpEnrolled { recovery_codes } => (secret, recovery_codes),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn the_second_factor_is_enforced_and_each_code_works_once() {
    let h = Harness::new().await;
    let mut a = h.user("alice").await;
    let enrolled_at = now();
    let (secret, recovery) = enrol(&mut a).await;
    assert_eq!(recovery.len(), 10);

    let mut c = h.connect();
    let code = |code: &str| ClientMsg::TotpVerify {
        code: code.to_string().into(),
    };
    c.refused(code("000000"), ErrorCode::Protocol).await; // password first
    assert_eq!(
        c.ask(login("alice", PASSWORD)).await,
        ServerMsg::TotpRequired
    );
    c.refused(ClientMsg::Sync, ErrorCode::NotAuthenticated)
        .await;
    // The code that confirmed the enrolment is spent.
    let spent = totp::code_at(&secret, enrolled_at).unwrap();
    c.refused(code(&spent), ErrorCode::InvalidTotp).await;
    // The next one works, once.
    let next = totp::code_at(&secret, now() + 30).unwrap();
    assert!(matches!(
        c.ask(code(&next)).await,
        ServerMsg::LoginOk { .. }
    ));
    let mut d = h.connect();
    d.ask(login("alice", PASSWORD)).await;
    d.refused(code(&next), ErrorCode::InvalidTotp).await;
    // So does a recovery code.
    let spare = recovery[3].expose().to_lowercase();
    assert!(matches!(
        d.ask(code(&spare)).await,
        ServerMsg::LoginOk { .. }
    ));
    let mut e = h.connect();
    e.ask(login("alice", PASSWORD)).await;
    e.refused(code(&spare), ErrorCode::InvalidTotp).await;

    // Turning it off takes both factors.
    let off = |password: &str, code: &str| ClientMsg::TotpDisable {
        password: password.to_string().into(),
        code: code.to_string().into(),
    };
    let spare = recovery[4].expose();
    a.refused(off("pas le bon", spare), ErrorCode::BadCredentials)
        .await;
    a.refused(off(PASSWORD, "AAAA-AAAA"), ErrorCode::InvalidTotp)
        .await;
    a.done(off(PASSWORD, spare)).await;
    h.connect().login("alice", PASSWORD).await;
}

#[tokio::test]
async fn starting_an_enrolment_changes_nothing_until_confirmed() {
    let h = Harness::new().await;
    let mut a = h.user("alice").await;
    let begin = |password: &str| ClientMsg::TotpEnrollBegin {
        password: password.to_string().into(),
    };
    a.refused(begin("pas le bon"), ErrorCode::BadCredentials)
        .await;
    a.ask(begin(PASSWORD)).await;
    let wrong = ClientMsg::TotpEnrollConfirm {
        code: "000000".to_string().into(),
    };
    a.refused(wrong, ErrorCode::InvalidTotp).await;
    h.connect().login("alice", PASSWORD).await; // no second factor asked

    // And an active one cannot be replaced by merely starting another.
    enrol(&mut a).await;
    a.refused(begin(PASSWORD), ErrorCode::Invalid).await;
    let r = h.connect().ask(login("alice", PASSWORD)).await;
    assert_eq!(r, ServerMsg::TotpRequired);
}

#[tokio::test]
async fn sessions_are_listed_and_ended_one_by_one() {
    let h = Harness::new().await;
    let mut laptop = h.user("alice").await;
    let mut phone = h.connect();
    phone.login("alice", PASSWORD).await;
    let sessions = |r: ServerMsg| -> Vec<SessionInfo> {
        match r {
            ServerMsg::SessionList { sessions } => sessions,
            other => panic!("{other:?}"),
        }
    };
    let list = sessions(laptop.ask(ClientMsg::ListSessions).await);
    assert_eq!(list.len(), 2);
    let other = list.iter().find(|s| !s.current).unwrap().id;
    laptop
        .done(ClientMsg::RevokeSession { session: other })
        .await;
    assert_eq!(phone.closing(), Some(CloseCode::SessionEnded));
    assert_eq!(laptop.closing(), None);
    laptop
        .refused(
            ClientMsg::RevokeSession { session: other },
            ErrorCode::NotFound,
        )
        .await;
    h.connect()
        .refused(resume(&phone.token), ErrorCode::BadCredentials)
        .await;

    // Nobody can end someone else's.
    let mut bob = h.user("bob").await;
    let theirs = sessions(laptop.ask(ClientMsg::ListSessions).await)[0].id;
    bob.refused(
        ClientMsg::RevokeSession { session: theirs },
        ErrorCode::NotFound,
    )
    .await;
    // Logging out ends this one for good.
    laptop.done(ClientMsg::Logout).await;
    laptop
        .refused(ClientMsg::Sync, ErrorCode::NotAuthenticated)
        .await;
    laptop
        .refused(resume(&laptop.token.clone()), ErrorCode::BadCredentials)
        .await;
}

#[tokio::test]
async fn changing_the_password_disconnects_the_other_devices() {
    let h = Harness::new().await;
    let mut laptop = h.user("alice").await;
    let mut phone = h.connect();
    phone.login("alice", PASSWORD).await;
    let change = |current: &str| ClientMsg::ChangePassword {
        current: current.to_string().into(),
        new_password: "tout nouveau !".to_string().into(),
    };
    laptop
        .refused(change("pas le bon"), ErrorCode::BadCredentials)
        .await;
    assert_eq!(
        laptop.ask(change(PASSWORD)).await,
        ServerMsg::PasswordChanged
    );
    assert_eq!(phone.closing(), Some(CloseCode::SessionEnded));
    assert_eq!(laptop.closing(), None);
    laptop.ask(ClientMsg::Sync).await;
}

#[tokio::test]
async fn a_new_display_name_reaches_those_who_know_you() {
    let h = Harness::new().await;
    let mut alice = h.user("alice").await;
    let mut bob = h.user("bob").await;
    let mut carol = h.user("carol").await;
    let dm = alice.dm(bob.id).await;
    alice.say(ova_proto::MessageTarget::Dm(dm), "salut").await;
    common::quiet([&mut alice, &mut bob, &mut carol]);
    let rename = |name: &str| ClientMsg::UpdateProfile {
        display_name: name.into(),
    };
    let r = alice.ask(rename("  Alice\x1b[2J  du Pays ")).await;
    let ServerMsg::UserUpdated { user } = r else {
        panic!("{r:?}");
    };
    assert_eq!(user.display_name, "Alice[2J du Pays", "no escape sequence");
    assert_eq!(bob.events(), [ServerMsg::UserUpdated { user }]);
    assert!(carol.events().is_empty());
    for bad in ["", " \x07 ", &"x".repeat(41)] {
        alice.refused(rename(bad), ErrorCode::Invalid).await;
    }
}

#[tokio::test]
async fn nothing_works_before_login() {
    use ova_proto::{MessageTarget as T, Permissions as P, VideoSource as V};
    let h = Harness::new().await;
    h.user("alice").await;
    let mut c = h.connect();
    assert_eq!(c.ask(ClientMsg::Ping).await, ServerMsg::Pong);
    assert!(matches!(
        c.ask(ClientMsg::Hello).await,
        ServerMsg::Welcome { .. }
    ));
    let s = String::new;
    let role = ova_proto::OverrideTarget::Role(1);
    for msg in [
        ClientMsg::Logout,
        ClientMsg::Sync,
        ClientMsg::UpdateProfile { display_name: s() },
        ClientMsg::ListSessions,
        ClientMsg::RevokeSession { session: 1 },
        ClientMsg::TotpEnrollBegin {
            password: s().into(),
        },
        ClientMsg::SearchUser {
            handle: "alice".into(),
        },
        ClientMsg::OpenDm { user: 1 },
        ClientMsg::CreateGroup {
            name: None,
            members: vec![1],
        },
        ClientMsg::RenameGroup { dm: 1, name: None },
        ClientMsg::AddToGroup { dm: 1, user: 1 },
        ClientMsg::LeaveGroup { dm: 1 },
        common::say(T::Dm(1), "x"),
        ClientMsg::EditMessage {
            message: 1,
            body: s(),
        },
        ClientMsg::DeleteMessage { message: 1 },
        ClientMsg::History {
            target: T::Dm(1),
            before: None,
            limit: 1,
        },
        ClientMsg::MarkRead {
            target: T::Dm(1),
            up_to: 1,
        },
        ClientMsg::Typing { target: T::Dm(1) },
        ClientMsg::AttachOffer { hash: s(), size: 1 },
        ClientMsg::AttachProof {
            hash: s(),
            window: vec![],
        },
        ClientMsg::AttachUpload {
            hash: s(),
            bytes: vec![],
        },
        ClientMsg::AttachFetch {
            message: 1,
            hash: s(),
        },
        ClientMsg::ListServers,
        ClientMsg::CreateServer { name: "x".into() },
        ClientMsg::OpenServer { server: 1 },
        ClientMsg::RenameServer {
            server: 1,
            name: s(),
        },
        ClientMsg::DeleteServer { server: 1 },
        ClientMsg::LeaveServer { server: 1 },
        ClientMsg::TransferServer { server: 1, to: 1 },
        ClientMsg::DeleteChannel { channel: 1 },
        ClientMsg::ListChannels { server: 1 },
        ClientMsg::DeleteRole { role: 1 },
        ClientMsg::ListRoles { server: 1 },
        ClientMsg::AssignRole {
            server: 1,
            member: 1,
            role: 1,
        },
        ClientMsg::UnassignRole {
            server: 1,
            member: 1,
            role: 1,
        },
        ClientMsg::ListMembers { server: 1 },
        ClientMsg::SetNickname {
            server: 1,
            member: 1,
            nickname: None,
        },
        ClientMsg::KickMember {
            server: 1,
            member: 1,
        },
        ClientMsg::BanMember {
            server: 1,
            member: 1,
            reason: s(),
        },
        ClientMsg::UnbanMember { server: 1, user: 1 },
        ClientMsg::ListBans { server: 1 },
        ClientMsg::CreateInvite {
            server: 1,
            expires_in_secs: None,
            max_uses: None,
        },
        ClientMsg::ListInvites { server: 1 },
        ClientMsg::RevokeInvite {
            server: 1,
            code: s(),
        },
        ClientMsg::JoinInvite { code: s() },
        ClientMsg::SetChannelPermissions {
            channel: 1,
            target: role,
            allow: P::empty(),
            deny: P::empty(),
        },
        ClientMsg::ClearChannelPermissions {
            channel: 1,
            target: role,
        },
        ClientMsg::ListChannelPermissions { channel: 1 },
        ClientMsg::JoinVoice {
            target: T::Channel(1),
        },
        ClientMsg::LeaveVoice,
        ClientMsg::SetMute { muted: true },
        ClientMsg::SetVideo {
            source: V::Camera,
            on: true,
        },
        ClientMsg::WatchVideo {
            user: 1,
            source: V::Camera,
            on: true,
        },
        ClientMsg::RequestKeyframe {
            user: 1,
            source: V::Camera,
        },
        ClientMsg::ResendVideo {
            user: 1,
            source: V::Camera,
            packets: vec![1],
        },
    ] {
        c.refused(msg, ErrorCode::NotAuthenticated).await;
    }
}

#[tokio::test]
async fn housekeeping_forgets_abandoned_accounts() {
    let h = Harness::with(|_| {}).await;
    h.connect().ask(register("alice")).await;
    h.svc.housekeeping().await;
    assert!(
        h.db.auth_by_email(email_of("alice"))
            .await
            .unwrap()
            .is_some(),
        "not so soon"
    );
    let tomorrow = ova_server::now_ms() + 24 * 3600 * 1000;
    assert_eq!(h.db.purge_unverified(tomorrow).await.unwrap(), 1);
    assert!(h
        .db
        .auth_by_email(email_of("alice"))
        .await
        .unwrap()
        .is_none());
}
