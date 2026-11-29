//! Small original, synthesized game cues. Windows playback uses the system wave API;
//! other platforms simply omit the sound output.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cue {
    Move,
    Check,
    Checkmate,
}

pub(crate) fn play(cue: Cue) {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        #[link(name = "winmm")]
        unsafe extern "system" {
            fn PlaySoundW(sound: *const u16, module: *mut c_void, flags: u32) -> i32;
        }
        const SND_ASYNC: u32 = 0x0001;
        const SND_NODEFAULT: u32 = 0x0002;
        const SND_MEMORY: u32 = 0x0004;
        let wav: &'static [u8] = match cue {
            Cue::Move => include_bytes!("../assets/sounds/move.wav"),
            Cue::Check => include_bytes!("../assets/sounds/check.wav"),
            Cue::Checkmate => include_bytes!("../assets/sounds/checkmate.wav"),
        };
        // PlaySoundW treats the pointer as a WAV buffer when SND_MEMORY is set.
        unsafe {
            let _ = PlaySoundW(
                wav.as_ptr().cast::<u16>(),
                std::ptr::null_mut(),
                SND_ASYNC | SND_MEMORY | SND_NODEFAULT,
            );
        }
    }
    #[cfg(not(windows))]
    let _ = cue;
}
