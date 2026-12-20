use crate::gamepads::Gamepads;
use crate::input::{self, KeyAction};
use crate::mapping::{Mappings, Mods};
use crate::NetplayGuestWindow;
use romp_netplay::{GuestAudioQueue, GuestConfig, GuestEvent, NetplayGuest};
use romp_proto::msg::PadState;
use sdl3_sys::audio::{
    SDL_AudioFormat, SDL_AudioSpec, SDL_AudioStream, SDL_DestroyAudioStream,
    SDL_OpenAudioDeviceStream, SDL_PutAudioStreamData, SDL_ResumeAudioStreamDevice,
    SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK,
};
use sdl3_sys::init::{SDL_InitSubSystem, SDL_INIT_AUDIO};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;
use tracing::{info, warn};

/// Active Netplay Guest session window, audio stream, and 60 Hz poll timer.
pub struct GuestSession {
    window: NetplayGuestWindow,
    _timer: Timer,
    _state: Rc<RefCell<GuestState>>,
}

struct GuestState {
    guest: NetplayGuest,
    events: tokio::sync::mpsc::UnboundedReceiver<GuestEvent>,
    audio: Option<GuestAudioOutput>,
    audio_queue: GuestAudioQueue,
    audio_scratch: Vec<i16>,
    muted: bool,
    key_pad: PadState,
    prev_menu_combo: bool,
    closed: bool,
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
        let Ok(bytes) = i32::try_from(std::mem::size_of_val(samples)) else {
            return;
        };
        // SAFETY: `self.stream` is a live SDL_AudioStream and `samples` is valid for `bytes` bytes.
        unsafe {
            SDL_PutAudioStreamData(self.stream, samples.as_ptr().cast(), bytes);
        }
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

    let state = Rc::new(RefCell::new(GuestState {
        guest,
        events,
        audio,
        audio_queue,
        audio_scratch: Vec::with_capacity(4096),
        muted: false,
        key_pad: PadState::default(),
        prev_menu_combo: false,
        closed: false,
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

    // Leave room button
    {
        let st = state.clone();
        let weak = window.as_weak();
        let cb = on_close_cell.clone();
        window.on_leave_room(move || {
            {
                let mut guard = st.borrow_mut();
                guard.closed = true;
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
                        w.set_player_slot(format!("P{}", player_index + 1).into());
                        w.set_players_text(players.join("  •  ").into());
                        w.set_status_text("Waiting for Host video stream...".into());
                    }
                    GuestEvent::PlayersChanged {
                        player_index,
                        players,
                    } => {
                        if let Some(idx) = player_index {
                            w.set_player_slot(format!("P{}", idx + 1).into());
                        }
                        w.set_players_text(players.join("  •  ").into());
                    }
                    GuestEvent::ConnectionState(s) => {
                        w.set_status_text(format!("WebRTC: {s}").into());
                    }
                    GuestEvent::HostLeft => {
                        w.set_has_video(false);
                        w.set_status_text("The Host closed the room.".into());
                        w.set_error_text("".into());
                    }
                    GuestEvent::Error(msg) => {
                        w.set_error_text(msg.into());
                    }
                    GuestEvent::Stopped => {
                        w.set_status_text("Disconnected.".into());
                    }
                }
            }

            // 2. Display latest decoded video frame
            if let Some(frame) = guard.guest.take_video_frame() {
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

            // 2b. Push any decoded 48 kHz stereo PCM audio into SDL3 playback stream
            {
                let GuestState {
                    audio,
                    audio_queue,
                    audio_scratch,
                    muted,
                    ..
                } = &mut *guard;
                audio_scratch.clear();
                if let Ok(mut q) = audio_queue.lock() {
                    audio_scratch.extend(q.drain(..));
                }
                if !*muted {
                    if let Some(out) = audio.as_mut() {
                        out.push_pcm(audio_scratch);
                    }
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
            guard.guest.stop();
        }
        let _ = self.window.hide();
    }
}
