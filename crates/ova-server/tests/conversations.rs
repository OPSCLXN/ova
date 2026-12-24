//! Direct conversations, groups, messages, presence, read state.

mod common;

use std::time::{Duration, Instant};

use common::{quiet, say, Harness, PASSWORD};
use ova_proto::{ClientMsg, DmSummary, ErrorCode, MessageTarget, Presence, ReadState, ServerMsg};

fn dm_ids(dms: &[DmSummary]) -> Vec<u64> {
    dms.iter().map(|d| d.id).collect()
}

async fn sync(c: &mut common::Conn) -> (Vec<DmSummary>, Vec<ReadState>, Vec<u64>) {
    match c.ask(ClientMsg::Sync).await {
        ServerMsg::Synced {
            dms, reads, online, ..
        } => (dms, reads, online),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn two_people_talk() {
    let h = Harness::new().await;
    let (mut a, mut b) = (h.user("alice").await, h.user("bob").await);
    let found = a
        .ask(ClientMsg::SearchUser {
            handle: " @Bob ".into(),
        })
        .await;
    assert!(matches!(found, ServerMsg::UserFound { user } if user.id == b.id));
    let missing = ClientMsg::SearchUser {
        handle: "personne".into(),
    };
    assert!(matches!(
        a.ask(missing).await,
        ServerMsg::UserNotFound { .. }
    ));

    let dm = a.dm(b.id).await;
    let target = MessageTarget::Dm(dm);
    // An empty conversation does not bother the other person…
    assert!(b.events().is_empty());
    assert!(sync(&mut b).await.0.is_empty());
    assert_eq!(dm_ids(&sync(&mut a).await.0), [dm]);

    // …the first message introduces it.
    let msg = a.say(target, "salut @bob").await;
    let got = b.events();
    assert!(matches!(&got[0], ServerMsg::DmOpened { dm: d } if d.id == dm));
    assert!(got.contains(&ServerMsg::Message { msg: msg.clone() }));
    assert!(got.contains(&ServerMsg::Presence {
        user: a.id,
        presence: Presence::Online
    }));
    let (dms, reads, online) = sync(&mut b).await;
    assert_eq!((dm_ids(&dms), online), (vec![dm], vec![a.id]));
    assert_eq!((reads[0].unread, reads[0].mentions), (1, 1));

    // Both ends of a conversation find the same one.
    assert_eq!(b.dm(a.id).await, dm);
    let answer = ClientMsg::SendMessage {
        target,
        body: "salut !".into(),
        attachments: vec![],
        reply_to: Some(msg.id),
    };
    let ServerMsg::Message { msg: answer } = b.ask(answer).await else {
        panic!("not sent");
    };
    assert_eq!(answer.reply_to, Some(msg.id));
    assert_eq!(a.history(target).await, [answer, msg], "latest first");
    a.refused(ClientMsg::OpenDm { user: a.id }, ErrorCode::Invalid)
        .await;
    a.refused(ClientMsg::OpenDm { user: 9999 }, ErrorCode::NotFound)
        .await;
}

#[tokio::test]
async fn an_empty_conversation_is_only_there_for_whoever_opened_it() {
    let h = Harness::new().await;
    let (mut a, mut b) = (h.user("alice").await, h.user("bob").await);
    let dm = a.dm(b.id).await;
    let target = MessageTarget::Dm(dm);
    let rename = |name: &str| ClientMsg::UpdateProfile {
        display_name: name.into(),
    };
    // Bob knows nothing of it, nor that Alice comes, goes, changes her name or hesitates.
    a.ask(rename("Alice A.")).await;
    a.done(ClientMsg::Typing { target }).await;
    let id = a.id;
    a.hang_up().await;
    let mut a = h.connect();
    a.login("alice", PASSWORD).await;
    assert_eq!(a.id, id);
    assert!(b.events().is_empty());
    assert!(sync(&mut b).await.0.is_empty());
    assert_eq!(dm_ids(&sync(&mut a).await.0), [dm]);

    // He opens it too: it stays there for both, still empty.
    assert_eq!(b.dm(a.id).await, dm);
    assert_eq!(dm_ids(&sync(&mut b).await.0), [dm]);
    assert_eq!(dm_ids(&sync(&mut a).await.0), [dm]);
    quiet([&mut a, &mut b]);
    // So that whoever writes first, nobody has anything to discover.
    let msg = b.say(target, "bonjour").await;
    assert_eq!(a.events(), [ServerMsg::Message { msg: msg.clone() }]);
    // What was written there may go, the conversation does not.
    b.ask(ClientMsg::DeleteMessage { message: msg.id }).await;
    assert_eq!(dm_ids(&sync(&mut a).await.0), [dm]);
}

#[tokio::test]
async fn a_stranger_sees_nothing_and_touches_nothing() {
    let h = Harness::new().await;
    let (mut a, mut b, mut eve) = (
        h.user("alice").await,
        h.user("bob").await,
        h.user("eve").await,
    );
    let dm = a.dm(b.id).await;
    let target = MessageTarget::Dm(dm);
    let msg = a.say(target, "entre nous").await;
    quiet([&mut a, &mut b]);
    for m in [
        say(target, "coucou"),
        ClientMsg::History {
            target,
            before: None,
            limit: 10,
        },
        ClientMsg::MarkRead {
            target,
            up_to: msg.id,
        },
        ClientMsg::Typing { target },
        ClientMsg::JoinVoice { target },
        ClientMsg::EditMessage {
            message: msg.id,
            body: "x".into(),
        },
        ClientMsg::DeleteMessage { message: msg.id },
        ClientMsg::LeaveGroup { dm },
        ClientMsg::RenameGroup { dm, name: None },
        ClientMsg::AddToGroup { dm, user: eve.id },
    ] {
        eve.refused(m, ErrorCode::NotFound).await;
    }
    assert!(a.events().is_empty() && b.events().is_empty());
    assert_eq!(a.history(target).await, [msg]);
}

#[tokio::test]
async fn messages_can_be_corrected_and_removed_by_their_author() {
    let h = Harness::new().await;
    let (mut a, mut b) = (h.user("alice").await, h.user("bob").await);
    let target = MessageTarget::Dm(a.dm(b.id).await);
    let msg = a.say(target, "sallut").await;
    quiet([&mut b]);
    let edit = |body: &str| ClientMsg::EditMessage {
        message: msg.id,
        body: body.into(),
    };
    let r = a.ask(edit("salut")).await;
    assert!(
        matches!(&r, ServerMsg::MessageEdited { msg: m } if m.body == "salut" && m.edited_unix_ms.is_some())
    );
    assert_eq!(b.events(), [r]);
    a.refused(edit("  "), ErrorCode::Invalid).await;
    b.refused(edit("piraté"), ErrorCode::Forbidden).await;
    let delete = ClientMsg::DeleteMessage { message: msg.id };
    b.refused(delete.clone(), ErrorCode::Forbidden).await;
    let r = a.ask(delete.clone()).await;
    assert_eq!(
        r,
        ServerMsg::MessageDeleted {
            target,
            message: msg.id
        }
    );
    assert_eq!(b.events(), [r]);
    a.refused(delete, ErrorCode::NotFound).await;
    assert!(a.history(target).await.is_empty());
}

#[tokio::test]
async fn a_mention_that_comes_or_goes_is_told_to_whom_it_concerns() {
    let h = Harness::new().await;
    let (mut a, mut b) = (h.user("alice").await, h.user("bob").await);
    let mut eve = h.user("eve").await;
    let target = MessageTarget::Dm(a.dm(b.id).await);
    let msg = a.say(target, "@bob, et @eve qui n'est pas là").await;
    quiet([&mut b]);
    let edit = |body: &str| ClientMsg::EditMessage {
        message: msg.id,
        body: body.into(),
    };
    let count = |events: &[ServerMsg]| match events {
        [_, ServerMsg::ReadUpdated { state }] => (state.unread, state.mentions),
        other => panic!("{other:?}"),
    };
    a.ask(edit("et @eve qui n'est pas là")).await;
    assert_eq!(count(&b.events()), (1, 0));
    a.ask(edit("rien de neuf")).await;
    assert_eq!(b.events().len(), 1, "nothing changes for them");
    a.ask(edit("si, @bob")).await;
    assert_eq!(count(&b.events()), (1, 1));
    let up_to = msg.id;
    b.ask(ClientMsg::MarkRead { target, up_to }).await;
    a.ask(edit("rien, au fond")).await;
    assert_eq!(b.events().len(), 1, "it was read");

    let msg = a.say(target, "@bob ! @eve !").await;
    quiet([&mut b]);
    a.ask(ClientMsg::DeleteMessage { message: msg.id }).await;
    assert_eq!(count(&b.events()), (0, 0));
    assert!(eve.events().is_empty(), "she must not know they talk");
}

#[tokio::test]
async fn what_is_sent_is_cleaned_and_bounded() {
    let h = Harness::new().await;
    let (mut a, b) = (h.user("alice").await, h.user("bob").await);
    let target = MessageTarget::Dm(a.dm(b.id).await);
    let msg = a.say(target, "\n\x1b[2Jbonjour\r\n\ttoi\u{202E} \n").await;
    assert_eq!(msg.body, "[2Jbonjour\n    toi");
    for (body, code) in [
        ("", ErrorCode::Invalid),
        (" \n\x07", ErrorCode::Invalid),
        ("x".repeat(4001).as_str(), ErrorCode::TooLarge),
    ] {
        a.refused(say(target, body), code).await;
    }
    a.say(target, &"é".repeat(4000)).await;
}

#[tokio::test]
async fn a_flood_of_messages_is_slowed_down() {
    let h = Harness::new().await;
    let (mut a, b) = (h.user("alice").await, h.user("bob").await);
    let target = MessageTarget::Dm(a.dm(b.id).await);
    let mut sent = 0;
    for i in 0..100 {
        if let ServerMsg::Message { .. } = a.ask(say(target, &format!("{i}"))).await {
            sent += 1;
        }
    }
    assert!((10..40).contains(&sent), "{sent} sent out of 100");
}

#[tokio::test]
async fn reading_on_one_device_reads_on_all() {
    let h = Harness::new().await;
    let (mut a, mut b) = (h.user("alice").await, h.user("bob").await);
    let mut b2 = h.device_of(&b).await;
    let target = MessageTarget::Dm(a.dm(b.id).await);
    let first = a.say(target, "un").await;
    let second = a.say(target, "deux").await;
    // Every device receives messages.
    let got = b2.events();
    assert!(got.contains(&ServerMsg::Message {
        msg: second.clone()
    }));
    quiet([&mut b]);

    let read = |up_to| ClientMsg::MarkRead { target, up_to };
    let ServerMsg::ReadUpdated { state } = b.ask(read(first.id)).await else {
        panic!();
    };
    assert_eq!((state.last_read, state.unread), (first.id, 1));
    assert_eq!(state.counted_to, second.id);
    assert_eq!(b2.events(), [ServerMsg::ReadUpdated { state }]);
    b.ask(read(second.id)).await;
    // Never backwards.
    let ServerMsg::ReadUpdated { state } = b2.ask(read(first.id)).await else {
        panic!();
    };
    assert_eq!((state.last_read, state.unread), (second.id, 0));
    // Nor beyond what was said: what comes next is still to be read.
    b.ask(read(u64::MAX)).await;
    let third = a.say(target, "trois").await;
    let ServerMsg::ReadUpdated { state } = b.ask(read(first.id)).await else {
        panic!();
    };
    assert_eq!((state.last_read, state.unread), (second.id, 1));
    assert_eq!(state.counted_to, third.id);
    b.ask(read(third.id)).await;
    // One's own messages are not news, on any device.
    let mut a2 = h.device_of(&a).await;
    assert_eq!(sync(&mut a2).await.1[0].unread, 0);
}

#[tokio::test]
async fn history_comes_in_pages() {
    let h = Harness::new().await;
    let (mut a, mut b) = (h.user("alice").await, h.user("bob").await);
    let target = MessageTarget::Dm(a.dm(b.id).await);
    let mut ids = Vec::new();
    for i in 0..12 {
        ids.push(a.say(target, &format!("{i}")).await.id);
    }
    let mut before = None;
    let mut pages = Vec::new();
    loop {
        let ask = ClientMsg::History {
            target,
            before,
            limit: 5,
        };
        let ServerMsg::HistoryPage {
            messages,
            more,
            authors,
            ..
        } = b.ask(ask).await
        else {
            panic!();
        };
        assert_eq!(authors.iter().map(|u| u.id).collect::<Vec<_>>(), [a.id]);
        before = messages.last().map(|m| m.id);
        pages.push(messages.iter().map(|m| m.id).collect::<Vec<_>>());
        if !more {
            break;
        }
    }
    assert_eq!(pages.iter().map(Vec::len).collect::<Vec<_>>(), [5, 5, 2]);
    ids.reverse();
    assert_eq!(pages.concat(), ids, "latest first, nothing missing");
}

#[tokio::test]
async fn groups_come_and_go() {
    let h = Harness::new().await;
    let (mut a, mut b, mut c) = (
        h.user("alice").await,
        h.user("bob").await,
        h.user("carol").await,
    );
    let create = ClientMsg::CreateGroup {
        name: Some(" Week-end ".into()),
        members: vec![b.id, b.id],
    };
    let ServerMsg::DmOpened { dm } = a.ask(create).await else {
        panic!();
    };
    assert_eq!(dm.name.as_deref(), Some("Week-end"));
    assert_eq!(dm.participants.len(), 2);
    let here = |user| ServerMsg::Presence {
        user,
        presence: Presence::Online,
    };
    assert_eq!(
        b.events(),
        [ServerMsg::DmOpened { dm: dm.clone() }, here(a.id)],
        "with who is there"
    );
    assert_eq!(a.events(), [here(b.id)]);
    let target = MessageTarget::Dm(dm.id);
    let before = a.say(target, "avant carol").await;
    quiet([&mut a, &mut b, &mut c]);

    // Anyone in it can bring someone.
    let add = |user| ClientMsg::AddToGroup { dm: dm.id, user };
    let r = b.ask(add(c.id)).await;
    assert!(matches!(&r, ServerMsg::DmOpened { dm } if dm.participants.len() == 3));
    assert!(a.events().contains(&r));
    let got = c.events();
    assert!(got.contains(&r));
    assert!(
        got.contains(&ServerMsg::Presence {
            user: a.id,
            presence: Presence::Online
        }),
        "she sees who is there: {got:?}"
    );
    // What was said before she came is not marked as unread, and she is told so.
    let state = sync(&mut c).await.1[0];
    assert_eq!((state.unread, state.last_read), (0, before.id));
    assert!(got.contains(&ServerMsg::ReadUpdated { state }), "{got:?}");
    let msg = c.say(target, "me voilà").await;
    assert!(a
        .events()
        .contains(&ServerMsg::Message { msg: msg.clone() }));
    assert!(b.events().contains(&ServerMsg::Message { msg }));

    let rename = ClientMsg::RenameGroup {
        dm: dm.id,
        name: Some("Vacances".into()),
    };
    let r = c.ask(rename).await;
    assert!(matches!(&r, ServerMsg::DmOpened { dm } if dm.name.as_deref() == Some("Vacances")));
    quiet([&mut a, &mut b]);

    let r = b.ask(ClientMsg::LeaveGroup { dm: dm.id }).await;
    assert_eq!(r, ServerMsg::DmRemoved { dm: dm.id });
    assert!(matches!(&a.events()[..], [ServerMsg::DmOpened { dm }] if dm.participants.len() == 2));
    b.refused(say(target, "encore là ?"), ErrorCode::NotFound)
        .await;
    a.say(target, "il est parti").await;
    assert!(b.events().is_empty());

    // A conversation between two is not a group.
    let pair = a.dm(b.id).await;
    a.refused(
        ClientMsg::AddToGroup {
            dm: pair,
            user: c.id,
        },
        ErrorCode::Invalid,
    )
    .await;
    a.refused(ClientMsg::LeaveGroup { dm: pair }, ErrorCode::Invalid)
        .await;
    a.refused(
        ClientMsg::CreateGroup {
            name: None,
            members: (1000..1030).collect(),
        },
        ErrorCode::Invalid,
    )
    .await;
}

#[tokio::test]
async fn presence_follows_the_last_device() {
    let h = Harness::new().await;
    let (mut a, mut b, mut stranger) = (
        h.user("alice").await,
        h.user("bob").await,
        h.user("eve").await,
    );
    let target = MessageTarget::Dm(a.dm(b.id).await);
    a.say(target, "salut").await;
    quiet([&mut a, &mut b, &mut stranger]);
    let bob = b.id;
    let is = |presence| ServerMsg::Presence {
        user: bob,
        presence,
    };

    let second = h.device_of(&b).await;
    assert!(a.events().is_empty(), "already online");
    b.hang_up().await;
    assert!(a.events().is_empty(), "still online elsewhere");
    let token = second.token.clone();
    second.hang_up().await;
    assert_eq!(a.events(), [is(Presence::Offline)]);

    let mut back = h.connect();
    back.ask(ClientMsg::ResumeSession {
        token: token.into(),
    })
    .await;
    assert_eq!(a.events(), [is(Presence::Online)]);
    assert!(stranger.events().is_empty(), "strangers learn nothing");
}

#[tokio::test]
async fn typing_shows_to_the_others_only() {
    let h = Harness::new().await;
    let (mut a, mut b) = (h.user("alice").await, h.user("bob").await);
    let mut a2 = h.device_of(&a).await;
    let target = MessageTarget::Dm(a.dm(b.id).await);
    a.say(target, "bonjour").await;
    quiet([&mut a, &mut a2, &mut b]);
    a.done(ClientMsg::Typing { target }).await;
    let expected = ServerMsg::UserTyping { target, user: a.id };
    assert_eq!(b.events(), [expected]);
    assert!(a2.events().is_empty());

    // Nobody can drown the others with it: beyond what fingers can do, it waits.
    let begun = Instant::now();
    for _ in 0..62 {
        a.done(ClientMsg::Typing { target }).await;
    }
    assert!(begun.elapsed() > Duration::from_millis(400));
}
