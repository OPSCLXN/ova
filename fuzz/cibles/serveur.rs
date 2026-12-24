//! Three people who ask the server anything, in any order: each request gets one answer,
//! and never the one that tells of a mistake of ours.
#![no_main]

use libfuzzer_sys::fuzz_target;
use ova_fuzz::{Scene, PEOPLE};
use ova_proto::ClientMsg;
use postcard::take_from_bytes;

/// What costs a password is left out: it is slow on purpose.
fn is_slow(msg: &ClientMsg) -> bool {
    matches!(
        msg,
        ClientMsg::Register { .. }
            | ClientMsg::Login { .. }
            | ClientMsg::ChangePassword { .. }
            | ClientMsg::ResetPassword { .. }
            | ClientMsg::TotpEnrollBegin { .. }
            | ClientMsg::TotpDisable { .. }
    )
}

async fn live(mut rest: &[u8]) {
    let mut scene = Scene::new().await;
    for _ in 0..200 {
        let Some((who, after)) = rest.split_first() else {
            break;
        };
        let Ok((msg, after)) = take_from_bytes::<ClientMsg>(after) else {
            break;
        };
        rest = after;
        if !is_slow(&msg) {
            scene.ask(usize::from(*who) % PEOPLE.len(), msg).await;
        }
    }
    scene.end().await;
}

fuzz_target!(|data: &[u8]| {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(live(data));
});
