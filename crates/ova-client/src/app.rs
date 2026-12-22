//! The TUI application state — a **reducer**, not a renderer.
//!
//! All the client's interaction logic lives here as pure state transitions, so
//! it is unit-testable without a terminal: navigation between servers and
//! channels, the message composer, folding server pushes into the view, and
//! turning a bound [`Action`] into the [`ClientMsg`] to send. The eventual
//! event loop is a thin shell: read a terminal key → map to an [`Action`] (or an
//! edit) via the [`crate::Keymap`], call [`AppState::on_action`] /
//! [`AppState::type_char`], send any resulting [`ClientMsg`], and draw the state
//! with `ova-ui`. Keeping it this way means the hard part is covered by tests.

use std::collections::HashMap;

use ova_proto::{
    Channel, ChannelId, ChatMessage, ClientMsg, GuildSummary, MessageTarget, ServerMsg, UserId,
    VideoSource, VoiceParticipant,
};

use crate::keymap::Action;

/// What currently has keyboard focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Focus {
    /// The server/channel sidebar (navigation keys move the selection).
    #[default]
    Sidebar,
    /// The message composer (typing edits the input buffer).
    Input,
}

/// Local view of the voice call the user is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceUi {
    /// The voice channel joined.
    pub channel: ChannelId,
    /// Local microphone mute (optimistic; confirmed by `VoiceState`).
    pub muted: bool,
    /// Local camera share state.
    pub camera: bool,
    /// Local screen share state.
    pub screen: bool,
    /// The roster last reported by the server.
    pub participants: Vec<VoiceParticipant>,
}

impl VoiceUi {
    fn new(channel: ChannelId) -> Self {
        Self {
            channel,
            muted: false,
            camera: false,
            screen: false,
            participants: Vec::new(),
        }
    }
}

/// The whole client UI state.
#[derive(Debug, Default)]
pub struct AppState {
    me: Option<UserId>,
    servers: Vec<GuildSummary>,
    selected_server: Option<usize>,
    /// Channels of the selected server.
    channels: Vec<Channel>,
    selected_channel: Option<usize>,
    /// Messages per channel (channel id → log, oldest first).
    messages: HashMap<ChannelId, Vec<ChatMessage>>,
    input: String,
    focus: Focus,
    /// Scroll offset (rows) in the current message view.
    scroll: u16,
    /// Transient status / error line.
    status: String,
    voice: Option<VoiceUi>,
    next_nonce: u64,
}

impl AppState {
    /// A fresh state for user `me`.
    #[must_use]
    pub fn new(me: UserId) -> Self {
        Self {
            me: Some(me),
            next_nonce: 1,
            ..Self::default()
        }
    }

    // --- read accessors (for the renderer) -------------------------------

    /// The signed-in user's id, if known.
    #[must_use]
    pub fn me(&self) -> Option<UserId> {
        self.me
    }

    /// The known servers.
    #[must_use]
    pub fn servers(&self) -> &[GuildSummary] {
        &self.servers
    }

    /// The selected server, if any.
    #[must_use]
    pub fn selected_server(&self) -> Option<&GuildSummary> {
        self.selected_server.and_then(|i| self.servers.get(i))
    }

    /// The selected server's channels.
    #[must_use]
    pub fn channels(&self) -> &[Channel] {
        &self.channels
    }

    /// The selected channel, if any.
    #[must_use]
    pub fn current_channel(&self) -> Option<&Channel> {
        self.selected_channel.and_then(|i| self.channels.get(i))
    }

    /// The message log of the selected channel.
    #[must_use]
    pub fn current_messages(&self) -> &[ChatMessage] {
        self.current_channel()
            .and_then(|c| self.messages.get(&c.id))
            .map_or(&[], Vec::as_slice)
    }

    /// The composer contents.
    #[must_use]
    pub fn input(&self) -> &str {
        &self.input
    }

    /// Current focus.
    #[must_use]
    pub fn focus(&self) -> Focus {
        self.focus
    }

    /// Scroll offset.
    #[must_use]
    pub fn scroll(&self) -> u16 {
        self.scroll
    }

    /// The status / error line.
    #[must_use]
    pub fn status(&self) -> &str {
        &self.status
    }

    /// The current voice-call view, if in a call.
    #[must_use]
    pub fn voice(&self) -> Option<&VoiceUi> {
        self.voice.as_ref()
    }

    // --- input editing (only meaningful when focused on the composer) ----

    /// Type a character into the composer.
    pub fn type_char(&mut self, c: char) {
        if self.focus == Focus::Input {
            self.input.push(c);
        }
    }

    /// Delete the last character of the composer.
    pub fn backspace(&mut self) {
        if self.focus == Focus::Input {
            self.input.pop();
        }
    }

    // --- the reducer -----------------------------------------------------

    /// Apply a bound [`Action`]; returns a [`ClientMsg`] to send, if any.
    pub fn on_action(&mut self, action: Action) -> Option<ClientMsg> {
        match action {
            Action::FocusInput => {
                self.focus = Focus::Input;
                None
            }
            Action::Help | Action::Quit => None, // handled by the shell
            Action::ScrollUp => {
                self.scroll = self.scroll.saturating_add(1);
                None
            }
            Action::ScrollDown => {
                self.scroll = self.scroll.saturating_sub(1);
                None
            }
            Action::Send => self.send_current(),
            Action::NextChannel => {
                self.step_channel(1);
                None
            }
            Action::PrevChannel => {
                self.step_channel(-1);
                None
            }
            Action::NextServer => self.step_server(1),
            Action::PrevServer => self.step_server(-1),
            Action::ToggleMute => {
                let v = self.voice.as_mut()?;
                v.muted = !v.muted;
                Some(ClientMsg::SetMute { muted: v.muted })
            }
            Action::ToggleCamera => {
                let v = self.voice.as_mut()?;
                v.camera = !v.camera;
                Some(ClientMsg::SetVideo {
                    source: VideoSource::Camera,
                    on: v.camera,
                })
            }
            Action::ToggleScreen => {
                let v = self.voice.as_mut()?;
                v.screen = !v.screen;
                Some(ClientMsg::SetVideo {
                    source: VideoSource::Screen,
                    on: v.screen,
                })
            }
        }
    }

    /// Join the selected channel's voice (if it is a voice channel).
    pub fn join_selected_voice(&mut self) -> Option<ClientMsg> {
        let ch = self.current_channel()?;
        if ch.kind != ova_proto::ChannelKind::Voice {
            return None;
        }
        let channel = ch.id;
        self.voice = Some(VoiceUi::new(channel));
        Some(ClientMsg::JoinVoice { channel })
    }

    fn send_current(&mut self) -> Option<ClientMsg> {
        let body = self.input.trim();
        if body.is_empty() {
            return None;
        }
        let channel = self.current_channel()?.id;
        let nonce = self.next_nonce;
        self.next_nonce += 1;
        let msg = ClientMsg::SendMessage {
            target: MessageTarget::Channel(channel),
            body: self.input.clone(),
            attachments: Vec::new(),
            nonce,
        };
        self.input.clear();
        Some(msg)
    }

    fn step_server(&mut self, delta: isize) -> Option<ClientMsg> {
        let next = step_index(self.selected_server, self.servers.len(), delta)?;
        if self.selected_server == Some(next) {
            return None; // already there — don't clear/re-request
        }
        self.selected_server = Some(next);
        // Switching servers clears the (now stale) channel list; the shell
        // sends the returned request and a `ChannelList` refills it.
        self.channels.clear();
        self.selected_channel = None;
        self.scroll = 0;
        let server = self.servers[next].id;
        Some(ClientMsg::ListChannels { server })
    }

    fn step_channel(&mut self, delta: isize) {
        if let Some(next) = step_index(self.selected_channel, self.channels.len(), delta) {
            self.selected_channel = Some(next);
            self.scroll = 0;
        }
    }

    /// Fold a server push into the view.
    pub fn on_server_msg(&mut self, msg: ServerMsg) {
        match msg {
            ServerMsg::ServerList { servers } => {
                self.servers = servers;
                if self.selected_server.is_none() && !self.servers.is_empty() {
                    self.selected_server = Some(0);
                }
            }
            ServerMsg::ServerCreated { server } | ServerMsg::JoinedServer { server } => {
                if !self.servers.iter().any(|s| s.id == server.id) {
                    self.servers.push(server);
                }
            }
            ServerMsg::ChannelList { server, channels } => {
                if self.selected_server().is_some_and(|s| s.id == server) {
                    self.channels = channels;
                    self.selected_channel = if self.channels.is_empty() {
                        None
                    } else {
                        Some(0)
                    };
                }
            }
            ServerMsg::ChannelCreated { channel } => {
                if self
                    .selected_server()
                    .is_some_and(|s| s.id == channel.server)
                {
                    self.channels.push(channel);
                }
            }
            ServerMsg::Message { msg } => {
                if let MessageTarget::Channel(ch) = msg.target {
                    self.messages.entry(ch).or_default().push(msg);
                }
            }
            ServerMsg::VoiceState {
                channel,
                participants,
            } => {
                let v = self.voice.get_or_insert_with(|| VoiceUi::new(channel));
                if v.channel == channel {
                    v.participants = participants;
                }
            }
            ServerMsg::VoiceLeft { channel } => {
                if self.voice.as_ref().is_some_and(|v| v.channel == channel) {
                    self.voice = None;
                }
            }
            ServerMsg::Error { detail, .. } => {
                self.status = detail;
            }
            _ => {}
        }
    }
}

/// Move a selection index by `delta`, clamped to `[0, len)`. `None` if empty.
fn step_index(current: Option<usize>, len: usize, delta: isize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let cur = current.unwrap_or(0) as isize;
    Some((cur + delta).clamp(0, len as isize - 1) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ova_proto::{ChannelKind, ServerId};

    fn guild(id: ServerId) -> GuildSummary {
        GuildSummary {
            id,
            name: format!("g{id}"),
            owner: 1,
        }
    }

    fn channel(id: ChannelId, server: ServerId, kind: ChannelKind) -> Channel {
        Channel {
            id,
            server,
            kind,
            name: format!("c{id}"),
            topic: String::new(),
            position: 0,
        }
    }

    fn chat(ch: ChannelId, body: &str) -> ChatMessage {
        ChatMessage {
            id: 0,
            target: MessageTarget::Channel(ch),
            author: 7,
            body: body.into(),
            attachments: Vec::new(),
            created_unix_ms: 0,
        }
    }

    fn with_channels() -> AppState {
        let mut app = AppState::new(1);
        app.on_server_msg(ServerMsg::ServerList {
            servers: vec![guild(10), guild(20)],
        });
        app.on_server_msg(ServerMsg::ChannelList {
            server: 10,
            channels: vec![
                channel(100, 10, ChannelKind::Text),
                channel(101, 10, ChannelKind::Voice),
            ],
        });
        app
    }

    #[test]
    fn server_list_selects_first() {
        let app = with_channels();
        assert_eq!(app.selected_server().unwrap().id, 10);
        assert_eq!(app.current_channel().unwrap().id, 100);
    }

    #[test]
    fn switching_server_requests_its_channels() {
        let mut app = with_channels();
        let out = app.on_action(Action::NextServer);
        assert_eq!(out, Some(ClientMsg::ListChannels { server: 20 }));
        assert_eq!(app.selected_server().unwrap().id, 20);
        assert!(app.channels().is_empty(), "stale channels cleared");
        // Clamped at the end.
        assert_eq!(app.on_action(Action::NextServer), None);
    }

    #[test]
    fn channel_navigation_moves_selection() {
        let mut app = with_channels();
        assert_eq!(app.current_channel().unwrap().id, 100);
        app.on_action(Action::NextChannel);
        assert_eq!(app.current_channel().unwrap().id, 101);
        app.on_action(Action::NextChannel); // clamped
        assert_eq!(app.current_channel().unwrap().id, 101);
        app.on_action(Action::PrevChannel);
        assert_eq!(app.current_channel().unwrap().id, 100);
    }

    #[test]
    fn composing_and_sending_a_message() {
        let mut app = with_channels();
        app.on_action(Action::FocusInput);
        for c in "hello".chars() {
            app.type_char(c);
        }
        app.backspace();
        assert_eq!(app.input(), "hell");
        let out = app.on_action(Action::Send);
        match out {
            Some(ClientMsg::SendMessage {
                target: MessageTarget::Channel(100),
                body,
                nonce,
                ..
            }) => {
                assert_eq!(body, "hell");
                assert_eq!(nonce, 1);
            }
            other => panic!("expected SendMessage, got {other:?}"),
        }
        assert!(app.input().is_empty(), "composer cleared after send");
        // Empty send is a no-op.
        assert_eq!(app.on_action(Action::Send), None);
    }

    #[test]
    fn incoming_message_lands_in_its_channel() {
        let mut app = with_channels();
        app.on_server_msg(ServerMsg::Message {
            msg: chat(100, "coucou"),
        });
        assert_eq!(app.current_messages().len(), 1);
        assert_eq!(app.current_messages()[0].body, "coucou");
        // A message for another channel doesn't show in the current view.
        app.on_server_msg(ServerMsg::Message {
            msg: chat(999, "elsewhere"),
        });
        assert_eq!(app.current_messages().len(), 1);
    }

    #[test]
    fn voice_toggles_emit_control_and_track_locally() {
        let mut app = with_channels();
        app.on_action(Action::NextChannel); // select the voice channel (101)
        let join = app.join_selected_voice();
        assert_eq!(join, Some(ClientMsg::JoinVoice { channel: 101 }));

        assert_eq!(
            app.on_action(Action::ToggleMute),
            Some(ClientMsg::SetMute { muted: true })
        );
        assert!(app.voice().unwrap().muted);
        assert_eq!(
            app.on_action(Action::ToggleScreen),
            Some(ClientMsg::SetVideo {
                source: VideoSource::Screen,
                on: true
            })
        );
        // Roster updates fold in.
        app.on_server_msg(ServerMsg::VoiceState {
            channel: 101,
            participants: vec![VoiceParticipant {
                user: 1,
                muted: true,
                camera: false,
                screen: true,
            }],
        });
        assert_eq!(app.voice().unwrap().participants.len(), 1);
        app.on_server_msg(ServerMsg::VoiceLeft { channel: 101 });
        assert!(app.voice().is_none());
    }

    #[test]
    fn toggles_without_a_call_do_nothing() {
        let mut app = with_channels();
        assert_eq!(app.on_action(Action::ToggleMute), None);
    }

    #[test]
    fn error_push_sets_status_line() {
        let mut app = with_channels();
        app.on_server_msg(ServerMsg::Error {
            code: ova_proto::ErrorCode::Forbidden,
            detail: "permission refusée".into(),
        });
        assert_eq!(app.status(), "permission refusée");
    }
}
