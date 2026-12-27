use crate::gamepads::Gamepads;
use crate::input::{self, KeyAction};
use crate::mapping::{Mappings, Mods};
use crate::NetplayGuestWindow;
use romp_netplay::{GuestAudioQueue, GuestConfig, GuestEvent, NetplayGuest};
use romp_proto::msg::PadState;
use sdl3_sys::audio::{
    SDL_AudioFormat, SDL_AudioSpec, SDL_AudioStream, SDL_DestroyAudioStream,
    SDL_OpenAudioDeviceStream, SDL_ResumeAudioStreamDevice, SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK,
};
use sdl3_sys::init::{SDL_InitSubSystem, SDL_INIT_AUDIO};
use slint::{
    ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer,
    TimerMode, VecModel,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use tr::tr;
use tracing::{info, warn};

/// The most the game's sound may be behind before what is waiting is dropped.
const MAX_GAME_DELAY_MS: usize = 160;

/// Active Netplay Guest session window, audio stream, and 60 Hz poll timer.
pub struct GuestSession {
    window: NetplayGuestWindow,
    _timer: Timer,
    _state: Rc<RefCell<GuestState>>,
}

struct GuestState {
    guest: NetplayGuest,
    _awake: crate::awake::Awake,
    events: tokio::sync::mpsc::UnboundedReceiver<GuestEvent>,
    audio: Option<GuestAudioOutput>,
    audio_queue: GuestAudioQueue,
    audio_scratch: Vec<i16>,
    muted: bool,
    volume: u8,
    key_pad: PadState,
    prev_menu_combo: bool,
    closed: bool,
    host_ended: bool,
    player_name: String,
    player_index: u8,
    player_slot: String,
    webrtc_state: String,
    host_encoder: String,
    video_size: (u32, u32),
    fps_frames: u32,
    fps_window: Instant,
    fps_value: u32,
    chat: Rc<VecModel<SharedString>>,
    chat_toasts: Vec<(Instant, SharedString)>,
    chat_toast_model: Rc<VecModel<SharedString>>,
    voice: crate::voice::VoiceEngine,
    mics: Vec<crate::voice::MicDevice>,
    mic_index: usize,
    mic_volume: u16,
    mic_gate: u8,
    speakers_model: Rc<VecModel<SharedString>>,
    speakers_last: Vec<String>,
}

struct GuestAudioOutput {
    stream: *mut SDL_AudioStream,
}

impl GuestAudioOutput {
    fn open() -> anyhow::Result<Self> {
        let spec = SDL_AudioSpec {
            format: SDL_AudioFormat::S16,
            channels: 2,
            freq: 48_000,
        };
        // SAFETY: SDL_InitSubSystem(SDL_INIT_AUDIO) and SDL_OpenAudioDeviceStream are thread-safe
        // SDL3 C APIs; passing a null callback opens the stream in push mode.
        let stream = unsafe {
            if !SDL_InitSubSystem(SDL_INIT_AUDIO) {
                return Err(anyhow::anyhow!("SDL_InitSubSystem(SDL_INIT_AUDIO) failed"));
            }
            let s = SDL_OpenAudioDeviceStream(
                SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK,
                &spec,
                None,
                std::ptr::null_mut(),
            );
            if s.is_null() {
                return Err(anyhow::anyhow!("SDL_OpenAudioDeviceStream failed"));
            }
            if !SDL_ResumeAudioStreamDevice(s) {
                SDL_DestroyAudioStream(s);
                return Err(anyhow::anyhow!("SDL_ResumeAudioStreamDevice failed"));
            }
            s
        };
        info!("Netplay guest SDL3 audio stream started (48 kHz stereo)");
        Ok(Self { stream })
    }

    fn push_pcm(&mut self, samples: &[i16]) {
        if samples.is_empty() {
            return;
        }
        // SAFETY: `self.stream` is live until `drop` and was opened as stereo `i16`.
        unsafe { crate::voice::play_without_delay(self.stream, samples, 2, MAX_GAME_DELAY_MS) };
    }
}

impl Drop for GuestAudioOutput {
    fn drop(&mut self) {
        if !self.stream.is_null() {
            // SAFETY: `self.stream` was created by SDL_OpenAudioDeviceStream and is destroyed once.
            unsafe {
                SDL_DestroyAudioStream(self.stream);
            }
            self.stream = std::ptr::null_mut();
        }
    }
}

/// Opens a dedicated `NetplayGuestWindow`, connects to the RomM Netplay room, starts audio
/// playback, and streams controller inputs to the Host.
pub fn open_guest_session(
    rt: &tokio::runtime::Handle,
    config: GuestConfig,
    game_title: &str,
    gamepads: Rc<RefCell<Gamepads>>,
    mappings: Mappings,
    on_close: Box<dyn FnOnce()>,
) -> anyhow::Result<GuestSession> {
    let room_name = config.room_name.clone();
    let player_name = config.player_name.clone();
    let (guest, events) = NetplayGuest::start(rt, config);

    let audio_queue = guest.audio_queue();
    let audio = match GuestAudioOutput::open() {
        Ok(out) => Some(out),
        Err(err) => {
            warn!(error = %err, "Failed to open audio output for Netplay guest; continuing muted");
            None
        }
    };

    let window = NetplayGuestWindow::new()?;
    window.set_window_title(format!("{game_title} — {room_name} (Guest) — RomP Netplay").into());
    window.set_room_name(room_name.into());
    window.set_status_text("Connecting to room...".into());

    let chat = Rc::new(VecModel::<SharedString>::default());
    let chat_toast_model = Rc::new(VecModel::<SharedString>::default());
    let speakers_model = Rc::new(VecModel::<SharedString>::default());
    let mics = crate::voice::list_microphones();
    window.set_chat_messages(ModelRc::from(chat.clone()));
    window.set_chat_toasts(ModelRc::from(chat_toast_model.clone()));
    window.set_speakers(ModelRc::from(speakers_model.clone()));
    if let Some(first_mic) = mics.first() {
        window.set_mic_label(first_mic.name.clone().into());
    }

    let state = Rc::new(RefCell::new(GuestState {
        guest,
        _awake: crate::awake::Awake::begin(),
        events,
        audio,
        audio_queue,
        audio_scratch: Vec::with_capacity(4096),
        muted: false,
        volume: 20,
        key_pad: PadState::default(),
        prev_menu_combo: false,
        closed: false,
        host_ended: false,
        player_name,
        player_index: 1,
        player_slot: "P2".into(),
        webrtc_state: "connecting".into(),
        host_encoder: String::new(),
        video_size: (0, 0),
        fps_frames: 0,
        fps_window: Instant::now(),
        fps_value: 0,
        chat,
        chat_toasts: Vec::new(),
        chat_toast_model,
        voice: crate::voice::VoiceEngine::new(),
        mics,
        mic_index: 0,
        mic_volume: 100,
        mic_gate: 1,
        speakers_model,
        speakers_last: Vec::new(),
    }));

    let on_close_cell = Rc::new(RefCell::new(Some(on_close)));

    // Keyboard input -> key_pad
    {
        let st = state.clone();
        let map = mappings.clone();
        window.on_key_down(move |text| {
            if let Some(KeyAction::Button(btn)) =
                input::map_key(text.as_str(), Mods::default(), &map)
            {
                if btn < 16 {
                    st.borrow_mut().key_pad.buttons |= 1u16 << btn;
                }
            }
        });
    }
    {
        let st = state.clone();
        let map = mappings.clone();
        window.on_key_up(move |text| {
            if let Some(KeyAction::Button(btn)) =
                input::map_key(text.as_str(), Mods::default(), &map)
            {
                if btn < 16 {
                    st.borrow_mut().key_pad.buttons &= !(1u16 << btn);
                }
            }
        });
    }

    // Mute toggle
    {
        let st = state.clone();
        let weak = window.as_weak();
        window.on_toggle_mute(move || {
            let mut guard = st.borrow_mut();
            guard.muted = !guard.muted;
            let next = guard.muted;
            if let Some(w) = weak.upgrade() {
                w.set_muted(next);
            }
        });
    }

    // Independent guest volume slider (0..=100)
    {
        let st = state.clone();
        let weak = window.as_weak();
        window.on_volume_changed(move |vol| {
            let clamped = vol.clamp(0, 100) as u8;
            let mut guard = st.borrow_mut();
            guard.volume = clamped;
            if clamped > 0 && guard.muted {
                guard.muted = false;
                if let Some(w) = weak.upgrade() {
                    w.set_muted(false);
                }
            }
        });
    }

    // Fullscreen toggle
    {
        let weak = window.as_weak();
        window.on_toggle_fullscreen(move || {
            if let Some(w) = weak.upgrade() {
                let fs = !w.window().is_fullscreen();
                w.window().set_fullscreen(fs);
            }
        });
    }

    // Room chat send
    {
        let st = state.clone();
        window.on_send_chat(move |text| {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return;
            }
            let mut guard = st.borrow_mut();
            guard.guest.send_chat(trimmed.to_string());
            let line: SharedString =
                format!("{} {}: {trimmed}", guard.player_slot, guard.player_name).into();
            if guard.chat.row_count() >= 40 {
                guard.chat.remove(0);
            }
            guard.chat.push(line.clone());
            guard.push_toast(line);
        });
    }

    // Voice chat controls
    {
        let st = state.clone();
        let weak = window.as_weak();
        window.on_toggle_mic(move || {
            let mut guard = st.borrow_mut();
            let target = !guard.voice.is_enabled();
            guard.voice.set_enabled(target);
            let active = guard.voice.is_enabled();
            if target && !active {
                guard.push_toast(tr!("Could not open the microphone.").into());
            }
            if let Some(w) = weak.upgrade() {
                w.set_mic_enabled(active);
            }
        });
    }
    {
        let st = state.clone();
        let weak = window.as_weak();
        window.on_step_mic(move |delta| {
            let mut guard = st.borrow_mut();
            if guard.mics.is_empty() {
                guard.mics = crate::voice::list_microphones();
            }
            if guard.mics.is_empty() {
                return;
            }
            let len = guard.mics.len() as i32;
            let next = (guard.mic_index as i32 + delta).rem_euclid(len) as usize;
            guard.mic_index = next;
            let (id, name) = {
                let d = &guard.mics[next];
                (d.id, d.name.clone())
            };
            guard.voice.set_mic_id(id);
            if let Some(w) = weak.upgrade() {
                w.set_mic_label(name.into());
                w.set_mic_enabled(guard.voice.is_enabled());
            }
        });
    }
    {
        let st = state.clone();
        let weak = window.as_weak();
        window.on_step_mic_volume(move |delta| {
            let mut guard = st.borrow_mut();
            let next = (i32::from(guard.mic_volume) + delta * 10).clamp(20, 150) as u16;
            guard.mic_volume = next;
            guard.voice.set_gain_pct(next);
            if let Some(w) = weak.upgrade() {
                w.set_mic_volume(i32::from(next));
            }
        });
    }
    {
        let st = state.clone();
        let weak = window.as_weak();
        window.on_step_mic_gate(move |delta| {
            let mut guard = st.borrow_mut();
            let next = (i32::from(guard.mic_gate) + delta).clamp(0, 2) as u8;
            guard.mic_gate = next;
            guard.voice.set_gate_level(next);
            if let Some(w) = weak.upgrade() {
                w.set_mic_gate_label(crate::voice::VoiceEngine::gate_label(next).into());
            }
        });
    }

    // Leave room button
    {
        let st = state.clone();
        let weak = window.as_weak();
        let cb = on_close_cell.clone();
        window.on_leave_room(move || {
            {
                let mut guard = st.borrow_mut();
                guard.closed = true;
                guard.voice.shutdown();
                guard.guest.stop();
            }
            if let Some(w) = weak.upgrade() {
                let _ = w.hide();
            }
            if let Some(f) = cb.borrow_mut().take() {
                f();
            }
        });
    }

    // Window close (X button)
    {
        let st = state.clone();
        let cb = on_close_cell.clone();
        window.window().on_close_requested(move || {
            {
                let mut guard = st.borrow_mut();
                guard.closed = true;
                guard.voice.shutdown();
                guard.guest.stop();
            }
            if let Some(f) = cb.borrow_mut().take() {
                f();
            }
            slint::CloseRequestResponse::HideWindow
        });
    }

    // 60 Hz timer: drain signaling events, update latest video frame, poll gamepads & send inputs.
    let timer = Timer::default();
    {
        let st = state.clone();
        let weak = window.as_weak();
        let pads = gamepads;
        let map = mappings;
        timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
            let Some(w) = weak.upgrade() else {
                return;
            };
            let mut guard = st.borrow_mut();
            if guard.closed {
                return;
            }

            // 1. Drain GuestEvents
            while let Ok(ev) = guard.events.try_recv() {
                match ev {
                    GuestEvent::Joined {
                        player_index,
                        players,
                    } => {
                        guard.player_index = player_index;
                        guard.player_slot = format!("P{}", player_index + 1);
                        w.set_player_slot(guard.player_slot.clone().into());
                        w.set_players_text(players.join("  •  ").into());
                        w.set_status_text("Waiting for Host video stream…".into());
                    }
                    GuestEvent::PlayersChanged {
                        player_index,
                        players,
                    } => {
                        if let Some(idx) = player_index {
                            guard.player_index = idx;
                            guard.player_slot = format!("P{}", idx + 1);
                            w.set_player_slot(guard.player_slot.clone().into());
                        }
                        w.set_players_text(players.join("  •  ").into());
                    }
                    GuestEvent::ConnectionState(s) => {
                        guard.webrtc_state = s.clone();
                        if !guard.host_ended {
                            w.set_status_text(format!("WebRTC: {s}").into());
                        }
                    }
                    GuestEvent::Reconnecting => {
                        let line = tr!("Connection to the Host lost. Reconnecting…");
                        w.set_status_text(line.as_str().into());
                        guard.push_toast(line.into());
                    }
                    GuestEvent::RommLost => {
                        guard.push_toast(
                            tr!("Connection to RomM lost. The game goes on, without chat or new players.")
                                .into(),
                        );
                    }
                    GuestEvent::HostInfo { encoder, .. } => {
                        guard.host_encoder = encoder;
                    }
                    GuestEvent::Chat { slot, message } => {
                        let prefix = slot.map(|s| format!("P{} ", s + 1)).unwrap_or_default();
                        let line: SharedString =
                            format!("{prefix}{}: {}", message.player_name, message.message).into();
                        if guard.chat.row_count() >= 40 {
                            guard.chat.remove(0);
                        }
                        guard.chat.push(line.clone());
                        guard.push_toast(line);
                    }
                    GuestEvent::VoicePacket {
                        slot,
                        player_name,
                        opus,
                    } => {
                        guard.voice.play_remote(slot, &player_name, &opus);
                    }
                    GuestEvent::HostLeft => {
                        guard.show_end(&w);
                        w.set_status_text("The Host ended the stream.".into());
                        w.set_error_text("".into());
                    }
                    GuestEvent::Error(msg) => {
                        w.set_error_text(msg.into());
                    }
                    GuestEvent::Stopped => {
                        if !guard.host_ended {
                            // Otherwise the last picture would stay, as if the game had frozen.
                            if w.get_has_video() {
                                guard.show_end(&w);
                            }
                            w.set_status_text("Disconnected.".into());
                        }
                    }
                }
            }

            // 1b. Expire floating chat toasts after 6 seconds
            guard.prune_toasts();

            // 2. Display latest decoded video frame + update rolling FPS / stats HUD
            if !guard.host_ended {
                if let Some(frame) = guard.guest.take_video_frame() {
                    guard.video_size = (frame.width, frame.height);
                    guard.fps_frames += 1;
                    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                        &frame.rgba,
                        frame.width,
                        frame.height,
                    );
                    w.set_frame(Image::from_rgba8(buf));
                    if !w.get_has_video() {
                        w.set_has_video(true);
                    }
                }
            }
            if guard.fps_window.elapsed() >= Duration::from_secs(1) {
                guard.fps_value = guard.fps_frames;
                guard.fps_frames = 0;
                guard.fps_window = Instant::now();
                let (vw, vh) = guard.video_size;
                let enc_suffix = if guard.host_encoder.is_empty() {
                    String::new()
                } else {
                    format!("  ·  Host: {}", guard.host_encoder)
                };
                let stats = if vw > 0 && vh > 0 {
                    format!(
                        "{}  ·  {}×{}  ·  {} fps  ·  {}{}",
                        guard.player_slot, vw, vh, guard.fps_value, guard.webrtc_state, enc_suffix
                    )
                } else {
                    format!(
                        "{}  ·  {}{}",
                        guard.player_slot, guard.webrtc_state, enc_suffix
                    )
                };
                w.set_stats_text(stats.into());
            }

            // 2b. Push any decoded 48 kHz stereo PCM audio into SDL3 playback stream
            {
                let GuestState {
                    audio,
                    audio_queue,
                    audio_scratch,
                    muted,
                    volume,
                    ..
                } = &mut *guard;
                audio_scratch.clear();
                if let Ok(mut q) = audio_queue.lock() {
                    audio_scratch.extend(q.drain(..));
                }
                if !*muted && *volume > 0 {
                    let vol = i32::from(*volume);
                    if vol < 100 {
                        for s in audio_scratch.iter_mut() {
                            *s = ((i32::from(*s) * vol) / 100) as i16;
                        }
                    }
                    if let Some(out) = audio.as_mut() {
                        out.push_pcm(audio_scratch);
                    }
                }
            }

            // 2c. Poll local microphone capture & refresh speaking overlay
            if !guard.host_ended {
                let local_slot = guard.player_index;
                let local_name = guard.player_name.clone();
                let packets = guard.voice.poll_capture(local_slot, &local_name);
                for pkt in packets {
                    guard.guest.send_voice(pkt);
                }
                let speakers = guard.voice.active_speakers();
                if guard.speakers_last != speakers {
                    guard.speakers_last = speakers.clone();
                    guard
                        .speakers_model
                        .set_vec(speakers.into_iter().map(Into::into).collect::<Vec<_>>());
                }
            }

            // 3. Poll SDL3 gamepads + merge with keyboard state
            let mut combined = guard.key_pad;
            let mut menu_combo_held = false;
            {
                let mut gp = pads.borrow_mut();
                gp.poll();
                let states = gp.states(&map, false);
                if let Some(first) = states.first() {
                    combined.buttons |= first.state.buttons;
                    for (dst, src) in combined.axes.iter_mut().zip(first.state.axes.iter()) {
                        if *src != 0 {
                            *dst = *src;
                        }
                    }
                    menu_combo_held = first.opens_menu;
                }
            }

            if menu_combo_held && !guard.prev_menu_combo {
                w.set_menu_open(!w.get_menu_open());
            }
            guard.prev_menu_combo = menu_combo_held;

            if w.get_menu_open() {
                guard.guest.send_pad(PadState::default());
            } else {
                guard.guest.send_pad(combined);
            }
        });
    }

    window.show()?;

    Ok(GuestSession {
        window,
        _timer: timer,
        _state: state,
    })
}

impl GuestSession {
    pub fn close(&self) {
        {
            let mut guard = self._state.borrow_mut();
            guard.closed = true;
            guard.voice.shutdown();
            guard.guest.stop();
        }
        let _ = self.window.hide();
    }
}

const CHAT_TOAST_TTL: Duration = Duration::from_secs(6);

impl GuestState {
    /// Replaces the picture with the screen that says why it ended.
    fn show_end(&mut self, w: &NetplayGuestWindow) {
        self.host_ended = true;
        self.voice.shutdown();
        self.speakers_model.set_vec(Vec::new());
        self.speakers_last.clear();
        w.set_mic_enabled(false);
        w.set_has_video(false);
        w.set_host_ended(true);
        w.set_menu_open(false);
    }

    fn push_toast(&mut self, line: SharedString) {
        self.chat_toasts.push((Instant::now(), line));
        if self.chat_toasts.len() > 4 {
            let extra = self.chat_toasts.len() - 4;
            self.chat_toasts.drain(..extra);
        }
        let items: Vec<SharedString> = self.chat_toasts.iter().map(|(_, s)| s.clone()).collect();
        self.chat_toast_model.set_vec(items);
    }

    fn prune_toasts(&mut self) {
        let before = self.chat_toasts.len();
        self.chat_toasts
            .retain(|(ts, _)| ts.elapsed() < CHAT_TOAST_TTL);
        if self.chat_toasts.len() != before {
            let items: Vec<SharedString> =
                self.chat_toasts.iter().map(|(_, s)| s.clone()).collect();
            self.chat_toast_model.set_vec(items);
        }
    }
}
