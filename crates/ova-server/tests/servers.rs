//! Servers: channels, roles, permissions, moderation, invites.

mod common;

use common::{quiet, say, Conn, Harness};
use ova_proto::{
    ChannelKind, ClientMsg, ErrorCode, MessageTarget, OverrideTarget, Permissions as P,
    RemovalReason, Role, ServerId, ServerMsg,
};

/// A server owned by alice, with bob and carol as plain members.
async fn community(h: &Harness) -> (Conn, Conn, Conn, ServerId) {
    let (mut a, mut b, mut c) = (
        h.user("alice").await,
        h.user("bob").await,
        h.user("carol").await,
    );
    let s = a.new_server("Chez nous").await;
    a.bring(s, &mut b).await;
    a.bring(s, &mut c).await;
    quiet([&mut a, &mut b, &mut c]);
    (a, b, c, s)
}

fn everyone(roles: &[Role]) -> Role {
    roles.iter().find(|r| r.position == 0).unwrap().clone()
}

fn update(role: &Role, permissions: P, position: i32) -> ClientMsg {
    ClientMsg::UpdateRole {
        role: role.id,
        name: role.name.clone(),
        color: role.color,
        permissions,
        position,
    }
}

fn over(channel: u64, target: OverrideTarget, allow: P, deny: P) -> ClientMsg {
    ClientMsg::SetChannelPermissions {
        channel,
        target,
        allow,
        deny,
    }
}

#[tokio::test]
async fn a_new_server_is_ready_to_use() {
    let h = Harness::new().await;
    let mut a = h.user("alice").await;
    let mut a2 = h.device_of(&a).await;
    let s = a.new_server("  Chez  Alice ").await;
    assert!(matches!(&a2.events()[..], [ServerMsg::JoinedServer { server }] if server.id == s));
    let state = a.open(s).await;
    assert_eq!(state.server.name, "Chez Alice");
    assert_eq!(state.permissions, P::all());
    assert_eq!(state.roles.len(), 1);
    assert_eq!(state.members.len(), 1);
    let text = state.channels.iter().find(|c| c.kind == ChannelKind::Text);
    let general = MessageTarget::Channel(text.expect("somewhere to talk").id);
    a.say(general, "bienvenue chez moi").await;
    for bad in ["", "  ", "\x1b\x07", &"x".repeat(61)] {
        a.refused(
            ClientMsg::CreateServer { name: bad.into() },
            ErrorCode::Invalid,
        )
        .await;
    }
}

#[tokio::test]
async fn members_learn_who_comes_and_goes() {
    let h = Harness::new().await;
    let (mut a, mut b, mut c, s) = community(&h).await;
    let mut d = h.user("dave").await;
    let general = MessageTarget::Channel(a.open(s).await.channels[0].id);
    let before = a.say(general, "avant dave").await;
    b.events();
    let code = a.invite(s).await;
    // Typed by hand, without care.
    let typed = code.to_lowercase().replace('-', " ");
    let r = d.ask(ClientMsg::JoinInvite { code: typed }).await;
    assert!(matches!(&r, ServerMsg::JoinedServer { server } if server.id == s));
    let got = b.events();
    assert!(
        matches!(&got[0], ServerMsg::MemberJoined { member, .. } if member.user.id == d.id),
        "{got:?}"
    );
    assert!(matches!(&got[1], ServerMsg::Presence { user, .. } if *user == d.id));
    let state = d.open(s).await;
    assert_eq!((state.members.len(), state.online.len()), (4, 4));
    // What was said before he came is not news to him, only to the others.
    let left = |state: &ova_proto::ServerSnapshot| {
        let read = state.reads.iter().find(|r| r.target == general).unwrap();
        (read.last_read, read.unread)
    };
    assert_eq!(left(&state), (before.id, 0));
    assert_eq!(left(&b.open(s).await), (0, 1));
    // Joining twice is harmless.
    let r = d.ask(ClientMsg::JoinInvite { code }).await;
    assert!(matches!(r, ServerMsg::JoinedServer { .. }));
    quiet([&mut a, &mut b, &mut c, &mut d]);

    d.done(ClientMsg::LeaveServer { server: s }).await;
    let left = ServerMsg::MemberLeft {
        server: s,
        user: d.id,
        reason: RemovalReason::Left,
    };
    for x in [&mut a, &mut b, &mut c] {
        assert_eq!(x.events(), std::slice::from_ref(&left));
    }
    let gone = ServerMsg::ServerRemoved {
        server: s,
        reason: RemovalReason::Left,
    };
    assert_eq!(d.events(), [gone]);
    d.refused(ClientMsg::OpenServer { server: s }, ErrorCode::NotFound)
        .await;
}

#[tokio::test]
async fn a_private_channel_does_not_exist_for_others() {
    let h = Harness::new().await;
    let (mut a, mut b, mut c, s) = community(&h).await;
    let base = everyone(&a.open(s).await.roles);
    let staff = a.new_role(s, "Équipe", P::empty()).await;
    a.give_role(s, b.id, staff.id).await;
    let secret = a.new_channel(s, ChannelKind::Text, "secret").await.id;
    let den = a.new_channel(s, ChannelKind::Voice, "repaire").await.id;
    for ch in [secret, den] {
        let (all, team) = (
            OverrideTarget::Role(base.id),
            OverrideTarget::Role(staff.id),
        );
        a.done(over(ch, all, P::empty(), P::VIEW_CHANNEL)).await;
        a.done(over(ch, team, P::VIEW_CHANNEL, P::empty())).await;
    }
    quiet([&mut a, &mut b, &mut c]);
    let target = MessageTarget::Channel(secret);
    let msg = a.say(target, "chut @carol").await;

    // Those with the role see it and hear of it.
    let sees = |state: ova_proto::ServerSnapshot, ch| {
        let channel = state.channels.iter().any(|c| c.id == ch);
        let target = MessageTarget::Channel(ch);
        let read = state.reads.iter().any(|r| r.target == target);
        assert_eq!(channel, read);
        channel
    };
    assert!(sees(b.open(s).await, secret));
    assert!(b
        .events()
        .contains(&ServerMsg::Message { msg: msg.clone() }));
    // For the others there is nothing: not in lists, not in events, not by id.
    assert!(!sees(c.open(s).await, secret) && !sees(c.open(s).await, den));
    assert!(c.events().is_empty());
    let r = c.ask(ClientMsg::ListChannels { server: s }).await;
    assert!(matches!(r, ServerMsg::ChannelList { channels, .. }
        if channels.iter().all(|c| c.id != secret && c.id != den)));
    let ServerMsg::Synced {
        reads,
        channel_servers,
        ..
    } = c.ask(ClientMsg::Sync).await
    else {
        panic!();
    };
    assert!(reads.iter().all(|r| r.target != target && r.mentions == 0));
    assert!(channel_servers.iter().all(|(ch, _)| *ch != secret));
    for m in [
        ClientMsg::History {
            target,
            before: None,
            limit: 10,
        },
        say(target, "toc toc"),
        ClientMsg::MarkRead {
            target,
            up_to: msg.id,
        },
        ClientMsg::Typing { target },
        ClientMsg::EditMessage {
            message: msg.id,
            body: "x".into(),
        },
        ClientMsg::DeleteMessage { message: msg.id },
        ClientMsg::JoinVoice {
            target: MessageTarget::Channel(den),
        },
        ClientMsg::ListChannelPermissions { channel: secret },
        ClientMsg::DeleteChannel { channel: secret },
    ] {
        c.refused(m, ErrorCode::NotFound).await;
    }
    // Losing the role closes the door at once.
    a.done(ClientMsg::UnassignRole {
        server: s,
        member: b.id,
        role: staff.id,
    })
    .await;
    b.events();
    a.say(target, "entre nous").await;
    assert!(b.events().is_empty());
    b.refused(say(target, "?"), ErrorCode::NotFound).await;
}

#[tokio::test]
async fn plain_members_change_nothing() {
    let h = Harness::new().await;
    let (mut a, mut b, c, s) = community(&h).await;
    let state = a.open(s).await;
    let (ch, base) = (state.channels[0].id, everyone(&state.roles));
    for m in [
        ClientMsg::RenameServer {
            server: s,
            name: "x".into(),
        },
        ClientMsg::DeleteServer { server: s },
        ClientMsg::TransferServer {
            server: s,
            to: b.id,
        },
        ClientMsg::CreateChannel {
            server: s,
            kind: ChannelKind::Text,
            name: "x".into(),
            topic: String::new(),
        },
        ClientMsg::UpdateChannel {
            channel: ch,
            name: "x".into(),
            topic: String::new(),
            position: 0,
        },
        ClientMsg::DeleteChannel { channel: ch },
        ClientMsg::CreateRole {
            server: s,
            name: "x".into(),
            color: 0,
            permissions: P::empty(),
        },
        update(&base, P::all(), 0),
        ClientMsg::AssignRole {
            server: s,
            member: b.id,
            role: base.id,
        },
        ClientMsg::SetNickname {
            server: s,
            member: c.id,
            nickname: Some("x".into()),
        },
        ClientMsg::KickMember {
            server: s,
            member: c.id,
        },
        ClientMsg::BanMember {
            server: s,
            member: c.id,
            reason: String::new(),
        },
        ClientMsg::ListBans { server: s },
        ClientMsg::CreateInvite {
            server: s,
            expires_in_secs: None,
            max_uses: None,
        },
        ClientMsg::ListInvites { server: s },
        over(ch, OverrideTarget::Member(b.id), P::all(), P::empty()),
        ClientMsg::ListChannelPermissions { channel: ch },
    ] {
        b.refused(m, ErrorCode::Forbidden).await;
    }
    // A stranger does not even learn that the server exists.
    let mut eve = h.user("eve").await;
    for m in [
        ClientMsg::OpenServer { server: s },
        ClientMsg::ListMembers { server: s },
        ClientMsg::ListRoles { server: s },
        ClientMsg::LeaveServer { server: s },
        ClientMsg::DeleteRole { role: base.id },
        ClientMsg::KickMember {
            server: s,
            member: c.id,
        },
    ] {
        eve.refused(m, ErrorCode::NotFound).await;
    }
}

#[tokio::test]
async fn nobody_can_raise_themselves() {
    let h = Harness::new().await;
    let (mut a, mut b, c, s) = community(&h).await;
    // From top to bottom: chief, moderator (bob's), helper.
    let helper = a.new_role(s, "Aide", P::empty()).await;
    let moderator = a
        .new_role(s, "Modo", P::MANAGE_ROLES.union(P::KICK_MEMBERS))
        .await;
    let chief = a.new_role(s, "Chef", P::ADMINISTRATOR).await;
    for (role, position) in [(&helper, 1), (&moderator, 2), (&chief, 3)] {
        a.done(update(role, role.permissions, position)).await;
    }
    a.give_role(s, b.id, moderator.id).await;
    let roles = a.open(s).await.roles;
    let names: Vec<&str> = roles.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names[1..], ["Aide", "Modo", "Chef"]);
    let by_id = |id| roles.iter().find(|r| r.id == id).unwrap().clone();
    let (helper, moderator, chief) = (by_id(helper.id), by_id(moderator.id), by_id(chief.id));

    let give = |member, role: &Role| ClientMsg::AssignRole {
        server: s,
        member,
        role: role.id,
    };
    for (m, why) in [
        (give(b.id, &chief), "take a higher role"),
        (give(b.id, &moderator), "hand out one's own role"),
        (update(&moderator, P::all(), 2), "extend one's own role"),
        (update(&chief, P::empty(), 3), "weaken a higher role"),
        (update(&helper, P::BAN_MEMBERS, 1), "grant what one lacks"),
        (update(&helper, P::empty(), 2), "raise a role to one's own"),
        (ClientMsg::DeleteRole { role: chief.id }, "delete it"),
        (update(&everyone(&roles), P::all(), 0), "through everyone"),
        (
            ClientMsg::CreateRole {
                server: s,
                name: "x".into(),
                color: 0,
                permissions: P::ADMINISTRATOR,
            },
            "create a stronger role",
        ),
        (
            ClientMsg::KickMember {
                server: s,
                member: a.id,
            },
            "kick the owner",
        ),
    ] {
        println!("{why}");
        b.refused(m, ErrorCode::Forbidden).await;
    }
    // Within bounds, it works.
    b.done(update(&helper, P::KICK_MEMBERS, 1)).await;
    b.give_role(s, c.id, helper.id).await;

    // A channel override is no way around either.
    let ch = a.open(s).await.channels[0].id;
    let me = OverrideTarget::Member(b.id);
    let base = OverrideTarget::Role(everyone(&roles).id);
    b.refused(
        over(ch, me, P::MANAGE_MESSAGES, P::empty()),
        ErrorCode::Forbidden,
    )
    .await;
    b.refused(
        over(ch, base, P::MANAGE_MESSAGES, P::empty()),
        ErrorCode::Forbidden,
    )
    .await;
    // Nor can one lift a restriction on a permission one does not hold.
    a.done(over(ch, base, P::empty(), P::MANAGE_MESSAGES)).await;
    b.refused(
        ClientMsg::ClearChannelPermissions {
            channel: ch,
            target: base,
        },
        ErrorCode::Forbidden,
    )
    .await;
}

#[tokio::test]
async fn overrides_apply_in_order_everyone_roles_member() {
    let h = Harness::new().await;
    let (mut a, mut b, mut c, s) = community(&h).await;
    let state = a.open(s).await;
    let (ch, base) = (state.channels[0].id, everyone(&state.roles).id);
    let target = MessageTarget::Channel(ch);
    let writer = a.new_role(s, "Plume", P::empty()).await;
    a.give_role(s, b.id, writer.id).await;
    let write = P::SEND_MESSAGES;

    a.done(over(ch, OverrideTarget::Role(base), P::empty(), write))
        .await;
    c.refused(say(target, "x"), ErrorCode::Forbidden).await;
    c.refused(ClientMsg::Typing { target }, ErrorCode::Forbidden)
        .await;
    a.done(over(ch, OverrideTarget::Role(writer.id), write, P::empty()))
        .await;
    b.say(target, "j'ai le rôle").await;
    a.done(over(ch, OverrideTarget::Member(b.id), P::empty(), write))
        .await;
    b.refused(say(target, "x"), ErrorCode::Forbidden).await;
    a.done(over(ch, OverrideTarget::Member(c.id), write, P::empty()))
        .await;
    c.say(target, "une exception pour moi").await;

    let r = a
        .ask(ClientMsg::ListChannelPermissions { channel: ch })
        .await;
    assert!(matches!(r, ServerMsg::ChannelPermissions { overrides, .. } if overrides.len() == 4));
    a.done(ClientMsg::ClearChannelPermissions {
        channel: ch,
        target: OverrideTarget::Member(b.id),
    })
    .await;
    b.say(target, "de retour").await;
    // The owner is above all this.
    a.say(target, "moi, toujours").await;
}

#[tokio::test]
async fn moderators_keep_order() {
    let h = Harness::new().await;
    let (mut a, mut b, mut c, s) = community(&h).await;
    let powers = P::KICK_MEMBERS
        .union(P::BAN_MEMBERS)
        .union(P::MANAGE_MESSAGES);
    let role = a.new_role(s, "Modo", powers).await;
    a.give_role(s, b.id, role.id).await;
    let ch = a.open(s).await.channels[0].id;
    let msg = c.say(MessageTarget::Channel(ch), "vilain mot").await;
    let r = b.ask(ClientMsg::DeleteMessage { message: msg.id }).await;
    assert!(matches!(r, ServerMsg::MessageDeleted { .. }));
    quiet([&mut a, &mut b, &mut c]);

    // Kicked: out, but free to come back.
    b.done(ClientMsg::KickMember {
        server: s,
        member: c.id,
    })
    .await;
    let out = |reason| ServerMsg::ServerRemoved { server: s, reason };
    assert_eq!(c.events(), [out(RemovalReason::Kicked)]);
    c.refused(ClientMsg::OpenServer { server: s }, ErrorCode::NotFound)
        .await;
    a.bring(s, &mut c).await;
    c.events();

    // Banned: out for good, even with a valid invite.
    let ban = ClientMsg::BanMember {
        server: s,
        member: c.id,
        reason: "récidive".into(),
    };
    b.done(ban).await;
    assert_eq!(c.events(), [out(RemovalReason::Banned)]);
    let code = a.invite(s).await;
    c.refused(
        ClientMsg::JoinInvite { code: code.clone() },
        ErrorCode::Banned,
    )
    .await;
    let r = b.ask(ClientMsg::ListBans { server: s }).await;
    assert!(matches!(&r, ServerMsg::BanList { bans, .. }
        if bans.len() == 1 && bans[0].user.id == c.id && bans[0].reason == "récidive"));
    let unban = ClientMsg::UnbanMember {
        server: s,
        user: c.id,
    };
    b.done(unban.clone()).await;
    b.refused(unban, ErrorCode::NotFound).await;
    let r = c.ask(ClientMsg::JoinInvite { code }).await;
    assert!(matches!(r, ServerMsg::JoinedServer { .. }));

    // Someone who left can be banned too.
    let mut d = h.user("dave").await;
    b.done(ClientMsg::BanMember {
        server: s,
        member: d.id,
        reason: String::new(),
    })
    .await;
    let code = a.invite(s).await;
    d.refused(ClientMsg::JoinInvite { code }, ErrorCode::Banned)
        .await;
}

#[tokio::test]
async fn invites_run_out() {
    let h = Harness::new().await;
    let (mut a, _b, _c, s) = community(&h).await;
    let make = |expires_in_secs, max_uses| ClientMsg::CreateInvite {
        server: s,
        expires_in_secs,
        max_uses,
    };
    let code_of = |r| match r {
        ServerMsg::InviteCreated { code, .. } => code,
        other => panic!("{other:?}"),
    };
    let single = code_of(a.ask(make(None, Some(1))).await);
    let mut d = h.user("dave").await;
    let join = |code: &str| ClientMsg::JoinInvite { code: code.into() };
    assert!(matches!(
        d.ask(join(&single)).await,
        ServerMsg::JoinedServer { .. }
    ));
    let mut e = h.user("erin").await;
    e.refused(join(&single), ErrorCode::NotFound).await;
    e.refused(join("AAAA-AAAA-AAAA-AAAA"), ErrorCode::NotFound)
        .await;

    // Lifetimes are kept within reason, and expired invites do not work.
    let short = code_of(a.ask(make(Some(0), None)).await);
    let r = a.ask(ClientMsg::ListInvites { server: s }).await;
    let ServerMsg::InviteList { invites, .. } = r else {
        panic!();
    };
    let short_one = invites.iter().find(|i| i.code == short).unwrap();
    let lifetime = short_one.expires_unix_ms.unwrap() - short_one.created_unix_ms;
    assert_eq!(lifetime, 60_000);
    let later = ova_server::now_ms() + 61_000;
    assert_eq!(h.db.purge_invites(later).await.unwrap(), 2);
    e.refused(join(&short), ErrorCode::NotFound).await;

    let code = a.invite(s).await;
    a.done(ClientMsg::RevokeInvite {
        server: s,
        code: code.clone(),
    })
    .await;
    e.refused(join(&code), ErrorCode::NotFound).await;
    // Guessing is slow.
    let mut last = ServerMsg::Done;
    for _ in 0..12 {
        last = e.ask(join("BBBB-BBBB-BBBB-BBBB")).await;
    }
    assert!(matches!(last, ServerMsg::Error { code, .. } if code == ErrorCode::RateLimited));
}

#[tokio::test]
async fn every_member_hears_of_changes() {
    let h = Harness::new().await;
    let (mut a, mut b, mut c, s) = community(&h).await;
    let changed = ServerMsg::ServerChanged { server: s };
    let ch = a.new_channel(s, ChannelKind::Text, "actus").await;
    for m in [
        ClientMsg::RenameServer {
            server: s,
            name: "Ailleurs".into(),
        },
        ClientMsg::UpdateChannel {
            channel: ch.id,
            name: "nouvelles".into(),
            topic: "tout frais".into(),
            position: 0,
        },
        ClientMsg::SetNickname {
            server: s,
            member: b.id,
            nickname: Some("Bobby".into()),
        },
        ClientMsg::DeleteChannel { channel: ch.id },
    ] {
        quiet([&mut a, &mut b, &mut c]);
        a.done(m).await;
        for x in [&mut a, &mut b, &mut c] {
            assert_eq!(x.events(), std::slice::from_ref(&changed));
        }
    }
    let state = c.open(s).await;
    assert_eq!(state.server.name, "Ailleurs");
    let bob = state.members.iter().find(|m| m.user.id == b.id).unwrap();
    assert_eq!(bob.nickname.as_deref(), Some("Bobby"));
    assert!(state.channels.iter().all(|c| c.id != ch.id));
    // One's own nickname is one's own business.
    c.done(ClientMsg::SetNickname {
        server: s,
        member: c.id,
        nickname: Some("Caro".into()),
    })
    .await;
}

#[tokio::test]
async fn a_server_always_has_an_owner() {
    let h = Harness::new().await;
    let (mut a, mut b, mut c, s) = community(&h).await;
    let eve = h.user("eve").await;
    a.refused(ClientMsg::LeaveServer { server: s }, ErrorCode::Invalid)
        .await;
    let to = |to| ClientMsg::TransferServer { server: s, to };
    a.refused(to(eve.id), ErrorCode::NotFound).await;
    a.done(to(b.id)).await;
    a.refused(ClientMsg::DeleteServer { server: s }, ErrorCode::Forbidden)
        .await;
    a.done(ClientMsg::LeaveServer { server: s }).await;
    quiet([&mut a, &mut b, &mut c]);
    // Were it to change hands as someone leaves, the database would hold to it.
    assert!(!h.db.remove_member(s, b.id, None, 0).await.unwrap());
    assert!(!h.db.transfer_server(s, a.id).await.unwrap());
    assert_eq!(b.open(s).await.members.len(), 2);

    let ch = b.open(s).await.channels[0].id;
    b.done(ClientMsg::DeleteServer { server: s }).await;
    let gone = ServerMsg::ServerRemoved {
        server: s,
        reason: RemovalReason::Deleted,
    };
    assert_eq!(b.events(), std::slice::from_ref(&gone));
    assert_eq!(c.events(), [gone]);
    assert!(a.events().is_empty());
    c.refused(say(MessageTarget::Channel(ch), "?"), ErrorCode::NotFound)
        .await;
}
