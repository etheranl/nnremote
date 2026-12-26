//! `nn-core`: nnremote 统一核心库（身份、方向性零信任、三档网络策略、单 Iroh 传输、闭合 GOP 媒体管线、窗口树与剪贴板防泄露）。

pub mod abr;
pub mod audio;
pub mod clipboard;
pub mod error;
pub mod fec;
pub mod ffi;
pub mod file_transfer;
pub mod i18n;
pub mod identity;
pub mod keymap;
pub mod media;
pub mod policy;
pub mod proto;
pub mod session;
pub mod transport;
pub mod updater;
pub mod window;

pub use abr::{AbrController, AbrDecision, AbrObservation, AbrReason};
pub use audio::{
    decode_ima_adpcm_interleaved, encode_ima_adpcm_interleaved, is_silent_pcm, read_audio_packet,
    write_audio_packet, AudioCodec, AudioPacket, AUDIO_CHANNELS, AUDIO_FRAME_SAMPLES_PER_CH,
    AUDIO_SAMPLE_RATE,
};
pub use clipboard::{
    ClipboardGuard, ClipboardPayloadAction, ClipboardPrivacyFlags, DEFAULT_CLIPBOARD_INLINE_LIMIT,
};
pub use error::{NnError, Result};
pub use fec::{
    encode_au_to_fec_datagrams, encode_au_to_fec_datagrams_with_mtu, fec_decode_block,
    fec_encode_block, FecFrameReassembler, FecShardHeader, DEFAULT_FEC_SHARD_BYTES,
    FEC_DATAGRAM_MAGIC, MAX_FEC_FRAME_BYTES,
};
pub use file_transfer::{
    default_downloads_dir, receive_file_stream, sanitize_filename, send_file_stream,
    unique_destination_path, FileTransferHeader, ReceivedFileInfo, FILE_CHUNK_BYTES,
};
pub use i18n::{
    detect_system_language, load_language_pref, parse_locale_tag, save_language_pref, LanguagePref,
    ResolvedLanguage,
};
pub use identity::{
    DeviceIdentity, KnownHostRecord, PairingTicket, PermissionMask, TicketRegistry, TrustStore,
};
pub use media::{
    align_coded_dimensions, negotiate_video_profile, EncodedAccessUnit, EnqueueDecision, FrameKind,
    IdrController, NegotiatedVideoProfile, PreEncodeSlot, SubscriberVideoQueue, VideoCodec,
    VideoFrameHeader, VideoReceiverHub, VideoSegmentHeader, WindowDecodeFence,
    VIDEO_RESET_STALE_SEGMENT,
};
pub use policy::{discover_bind_targets, InterfaceClass, LocalBindTarget, NetworkPolicy};
pub use proto::{
    pick_best_display_mode, CodecCapabilities, ControlMsg, DisplayMode, DisplayModesInfo,
    DisplayScaleInfo, FastInputPacket, InputAction, StreamKind, StreamPreferences, ALPN,
};
pub use session::{EpochStamp, InputLease, SessionAuthority};
pub use transport::{
    classify_nat_diag_code, handle_host_connection, receive_video_segment,
    run_fec_datagram_receiver, scope_to_window_epoch, send_closed_gop_segment,
    send_file_on_connection, ActiveSessionInfo, CongestionMode, ControllerSession,
    EndpointBindOptions, FastInputSender, HostHooks, HostState, NatDiagnostics, NnEndpoint,
    PathSnapshot, SegmentRxSummary, SessionTelemetry, STREAM_PRIORITY_AUDIO, STREAM_PRIORITY_BULK,
    STREAM_PRIORITY_CONTROL, STREAM_PRIORITY_INPUT, STREAM_PRIORITY_VIDEO,
};
pub use updater::{
    parse_github_release_json, parse_release_json_for_platform, parse_release_json_with_mirror,
    parse_sha256sums_for_file, sha256_hex, update_check_urls, update_check_urls_with_custom,
    verify_file_sha256, SemVer, UpdateCheckResult, CURRENT_APP_VERSION, GITHUB_LATEST_RELEASE_API,
    GITHUB_RELEASES_PAGE, R2_PUBLIC_BASE_URL,
};
pub use window::{
    ContentInsets, CursorMode, CursorPosDatagram, CursorShapeUpdate, CursorTracker, LogicalRect,
    PopupOverlayFrame, ShareScope, SystemCursorShape, WindowGeometryAck, WindowNode, WindowTree,
};
