pub mod audio_cpal;
pub mod hotkey_fifo;
pub mod hotkey_global;
pub mod indicator_audio;
pub mod indicator_composite;
pub mod metrics_composite;
pub mod metrics_jsonl;
pub mod metrics_prometheus;
pub mod post_assist;
pub mod post_correction;
pub mod post_mode;
pub mod post_noop;
pub mod post_rewrite_anthropic;
pub mod post_rewrite_local;
pub mod transcribe_parakeet;

#[cfg(target_os = "macos")]
pub mod context_nsworkspace;
#[cfg(target_os = "macos")]
pub mod context_project;
#[cfg(target_os = "macos")]
pub mod indicator_menubar;
#[cfg(target_os = "macos")]
pub mod text_reader_ax;

pub mod insert_enigo;
