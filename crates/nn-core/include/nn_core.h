#ifndef NN_CORE_H
#define NN_CORE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct NnRuntimeHandle NnRuntimeHandle;
typedef struct NnHostHandle NnHostHandle;
typedef struct NnControllerHandle NnControllerHandle;

/* 网络策略代码 */
#define NN_POLICY_TAILNET_ONLY 1
#define NN_POLICY_LAN_AND_TAILNET 2
#define NN_POLICY_ALLOW_SELF_HOSTED_WAN 3
#define NN_POLICY_LOOPBACK_ONLY 4
#define NN_POLICY_PUBLIC_P2P 5
#define NN_POLICY_AUTO 6
#define NN_POLICY_LAN_ONLY 7

/* 视频编码格式 */
#define NN_CODEC_H264_8BIT 1
#define NN_CODEC_HEVC_8BIT_MAIN 2
#define NN_CODEC_HEVC_10BIT_MAIN10 3
#define NN_CODEC_HEVC_8BIT_444 4
#define NN_CODEC_HEVC_10BIT_444 5

/* 视频色彩空间与动态范围 */
#define NN_COLOR_SDR_BT709 0
#define NN_COLOR_HDR10_PQ 1

/* 仅在 NNREMOTE_VIDEO_TRACE 已启用时记录数字统计。1 解码完成，2 可见呈现，3 提交渲染。 */
#if defined(__APPLE__)
void nn_video_trace_point(uint8_t stage, uint64_t window, uint64_t segment,
                          uint64_t sequence, uint64_t value) __attribute__((weak_import));
static inline void nn_video_trace_if_available(uint8_t stage, uint64_t window, uint64_t segment,
                                                uint64_t sequence, uint64_t value) {
    if (nn_video_trace_point) nn_video_trace_point(stage, window, segment, sequence, value);
}
#else
void nn_video_trace_point(uint8_t stage, uint64_t window, uint64_t segment,
                          uint64_t sequence, uint64_t value);
#endif

/* 视频帧类型 */
#define NN_FRAME_IDR_WITH_CONFIG 1
#define NN_FRAME_PREDICTED 2
#define NN_FRAME_NON_REFERENCE 3

/* 共享目标类型 */
#define NN_SCOPE_SINGLE_WINDOW 1
#define NN_SCOPE_AUTHORIZED_APP 2
#define NN_SCOPE_DISPLAY 3

/* 输入事件类型 */
#define NN_INPUT_KEY_DOWN 1
#define NN_INPUT_KEY_UP 2
#define NN_INPUT_MOUSE_MOVE 3
#define NN_INPUT_MOUSE_DOWN 4
#define NN_INPUT_MOUSE_UP 5
#define NN_INPUT_MOUSE_CLICK 6
#define NN_INPUT_SCROLL 7
#define NN_INPUT_IME_COMMIT 8

/* 标准系统光标形状 */
#define NN_CURSOR_ARROW 1
#define NN_CURSOR_IBEAM 2
#define NN_CURSOR_POINTER 3
#define NN_CURSOR_RESIZE_EW 4
#define NN_CURSOR_RESIZE_NS 5
#define NN_CURSOR_CROSSHAIR 6

typedef struct {
    uint64_t window_epoch;
    uint64_t geometry_epoch;
    uint32_t codec_config_gen;
    uint64_t segment_id;
    uint64_t frame_seq;
    uint64_t pts_us;
    uint8_t codec;
    uint8_t kind;
    uint16_t coded_width;
    uint16_t coded_height;
    uint16_t visible_width;
    uint16_t visible_height;
} NnVideoFrameHeaderC;

typedef struct {
    uint64_t window_epoch;
    uint64_t geometry_epoch;
    uint64_t input_seq;
    uint8_t action_kind;
    uint8_t button;
    uint32_t scancode;
    float norm_x;
    float norm_y;
    float delta_x;
    float delta_y;
    const char *utf8_text; /* 仅 NN_INPUT_IME_COMMIT 有效，同步借用至调用返回 */
} NnInputEventC;

typedef struct {
    void *user_ctx;
    void (*on_subscribe)(void *ctx, uint64_t window_epoch, uint8_t scope_kind, uint64_t target_id, uint8_t negotiated_codec);
    void (*on_unsubscribe)(void *ctx, uint64_t window_epoch);
    void (*on_resize)(void *ctx, uint64_t window_epoch, uint32_t logical_w, uint32_t logical_h);
    void (*on_keyframe_requested)(void *ctx, uint64_t window_epoch, bool due_to_congestion);
    void (*on_input)(void *ctx, const NnInputEventC *event);
    void (*on_release_keys)(void *ctx, const uint32_t *scancodes, size_t count);
    void (*on_clipboard_text)(void *ctx, const char *text_utf8);
    void (*on_bitrate_target)(void *ctx, uint32_t bitrate_bps, uint8_t fec_redundancy_pct);
} NnHostCallbacksC;

typedef struct {
    void *user_ctx;
    /* data 指针为同步借用，仅在回调返回前有效；Swift 解码器须在返回前完成消费或拷贝 */
    void (*on_video_frame)(void *ctx, const NnVideoFrameHeaderC *header, const uint8_t *data, size_t len);
    void (*on_clipboard_text)(void *ctx, const char *text_utf8);
    void (*on_cursor_shape)(void *ctx, uint8_t shape_code, bool visible, bool captured_in_video);
} NnControllerCallbacksC;

/* 运行时与持久化信任库查询 */
NnRuntimeHandle *nn_runtime_create(void);
void nn_runtime_destroy(NnRuntimeHandle *rt);
void nn_string_free(char *ptr);
char *nn_known_hosts_json(const char *data_dir);

/* Host API */
NnHostHandle *nn_host_start(
    NnRuntimeHandle *rt,
    const char *data_dir,
    uint8_t policy_code,
    const char *relay_url_or_null,
    bool support_hevc_8bit,
    NnHostCallbacksC callbacks
);
char *nn_host_endpoint_id(const NnHostHandle *host);
char *nn_host_issue_ticket(NnHostHandle *host, uint64_t ttl_secs, bool read_only);
char *nn_host_authorized_controllers_json(NnHostHandle *host);
int32_t nn_host_revoke_controller(NnHostHandle *host, const char *controller_id);
int32_t nn_host_update_windows_json(NnHostHandle *host, const char *windows_json);
int32_t nn_host_send_clipboard_text(NnHostHandle *host, const char *text_utf8);
int32_t nn_host_send_cursor_shape(NnHostHandle *host, uint8_t shape_code, bool visible, bool captured_in_video);
/* data 在本函数返回前已同步拷贝进不可变引用计数 Bytes，严禁异步留存裸指针 */
int32_t nn_host_push_video_frame(
    NnHostHandle *host,
    const NnVideoFrameHeaderC *header,
    const uint8_t *data,
    size_t len
);
void nn_host_stop(NnHostHandle *host);

/* Controller API */
NnControllerHandle *nn_controller_connect_ticket(
    NnRuntimeHandle *rt,
    const char *data_dir,
    uint8_t policy_code,
    const char *relay_url_or_null,
    const char *ticket_str,
    const char *client_label,
    bool support_hevc_8bit,
    NnControllerCallbacksC callbacks
);
NnControllerHandle *nn_controller_connect_persisted(
    NnRuntimeHandle *rt,
    const char *data_dir,
    uint8_t policy_code,
    const char *relay_url_or_null,
    const char *host_endpoint_id,
    const char *client_label,
    bool support_hevc_8bit,
    NnControllerCallbacksC callbacks
);
uint64_t nn_controller_session_epoch(const NnControllerHandle *ctrl);
char *nn_controller_paths_json(NnControllerHandle *ctrl);

/* 顺序主动探测目标主机各通道（LAN / Tailscale / 公网 P2P / 自建中继）真实吞吐与空载/满载延迟，
 * 识别“低延迟低带宽”通道并返回 ChannelProbeReport JSON，调用方使用 nn_string_free 释放。 */
char *nn_probe_channels_json(
    NnRuntimeHandle *rt,
    const char *data_dir,
    const char *host_id_hex,
    const char *relay_url,
    const char *client_label,
    int high_spec_target);
char *nn_controller_list_windows_json(NnControllerHandle *ctrl);
int32_t nn_controller_subscribe_target(
    NnControllerHandle *ctrl,
    uint8_t scope_kind,
    uint64_t target_id,
    uint8_t preferred_codec,
    uint64_t *out_window_epoch,
    uint64_t *out_geometry_epoch,
    uint8_t *out_negotiated_codec
);
/* Per-subscription JSON. effectiveFps is null on legacy hosts. Free via nn_string_free. */
#if defined(__APPLE__)
char *nn_controller_video_status_v1(NnControllerHandle *ctrl, uint64_t window_epoch)
    __attribute__((weak_import));
static inline char *nn_video_status_if_available(NnControllerHandle *ctrl, uint64_t window_epoch) {
    return nn_controller_video_status_v1 ? nn_controller_video_status_v1(ctrl, window_epoch) : NULL;
}
#else
char *nn_controller_video_status_v1(NnControllerHandle *ctrl, uint64_t window_epoch);
#endif
int32_t nn_controller_unsubscribe_target(NnControllerHandle *ctrl, uint64_t window_epoch);
int32_t nn_controller_request_resize(
    NnControllerHandle *ctrl,
    uint64_t request_id,
    uint64_t window_epoch,
    uint32_t logical_w,
    uint32_t logical_h
);
int32_t nn_controller_request_keyframe(
    NnControllerHandle *ctrl,
    uint64_t window_epoch,
    bool due_to_congestion
);
int32_t nn_controller_acquire_input_lease(NnControllerHandle *ctrl, uint64_t ttl_ms);
int32_t nn_controller_send_input(NnControllerHandle *ctrl, const NnInputEventC *event);
int32_t nn_controller_send_clipboard_text(NnControllerHandle *ctrl, const char *text_utf8);
void nn_controller_disconnect(NnControllerHandle *ctrl);

uint32_t nn_macos_keycode_to_hid(uint16_t mac_keycode);
int32_t nn_hid_to_macos_keycode(uint32_t hid_code);

/* 系统音频、加密文件传输、会话保活检测与版本更新解析（向后兼容增量 C-ABI） */
typedef void (*NnFileReceivedFn)(void *ctx, const char *filename_utf8, const char *saved_path_utf8, uint64_t total_bytes);
typedef void (*NnAudioPcmFn)(void *ctx, uint64_t pts_us, uint32_t sample_rate, uint8_t channels, const int16_t *pcm_interleaved, size_t sample_count);

int32_t nn_host_set_file_received_callback(NnHostHandle *host, void *user_ctx, NnFileReceivedFn cb);
int32_t nn_host_push_audio_pcm(
    NnHostHandle *host,
    uint64_t pts_us,
    uint32_t sample_rate,
    uint8_t channels,
    const int16_t *pcm_interleaved,
    size_t sample_count
);
int32_t nn_controller_set_audio_callback(NnControllerHandle *ctrl, void *user_ctx, NnAudioPcmFn cb);
int32_t nn_controller_set_file_received_callback(NnControllerHandle *ctrl, void *user_ctx, NnFileReceivedFn cb);
int32_t nn_controller_send_file(NnControllerHandle *ctrl, const char *file_path_utf8);
bool nn_controller_is_alive(const NnControllerHandle *ctrl);
char *nn_update_check_urls_json(void);
char *nn_parse_github_release_json(const char *current_version, const char *release_json);

/* Parsec 风格固定 UDP 端口启动与 NAT/UPnP/路径诊断报告（向后兼容增量 C-ABI） */
NnHostHandle *nn_host_start_with_port(
    NnRuntimeHandle *rt,
    const char *data_dir,
    uint8_t policy_code,
    const char *relay_url_or_null,
    bool support_hevc_8bit,
    uint16_t udp_port,
    NnHostCallbacksC callbacks
);
char *nn_host_network_diagnostics_json(const NnHostHandle *host);
char *nn_controller_network_diagnostics_json(NnControllerHandle *ctrl);

/* 远端 Windows Host 显示器 DPI 缩放查询与实时切换（100%/125%/150%/175%/200%...） */
char *nn_controller_get_display_scale_json(NnControllerHandle *ctrl, uint32_t display_index);
char *nn_controller_set_display_scale_json(NnControllerHandle *ctrl, uint32_t display_index, uint32_t scale_pct);

/* Parsec / UU 远程风格：分辨率枚举/切换/断连还原 & 帧率/码率/光标偏好（Windows & macOS 通用） */
typedef size_t (*NnHostGetDisplayModesFn)(void *ctx, uint32_t display_index, char *out_json_buf, size_t out_buf_cap);
typedef int32_t (*NnHostSetDisplayModeFn)(
    void *ctx,
    uint32_t display_index,
    uint32_t width,
    uint32_t height,
    uint32_t refresh_hz,
    bool restore_on_disconnect,
    char *out_json_buf,
    size_t out_buf_cap
);
typedef void (*NnHostSetStreamPrefsFn)(void *ctx, uint32_t max_fps, uint32_t max_bitrate_mbps, bool show_remote_cursor);
typedef void (*NnHostSessionDisconnectedFn)(void *ctx);

int32_t nn_host_set_display_callbacks(
    NnHostHandle *host,
    void *user_ctx,
    NnHostGetDisplayModesFn on_get_modes,
    NnHostSetDisplayModeFn on_set_mode,
    NnHostSetStreamPrefsFn on_set_stream_prefs,
    NnHostSessionDisconnectedFn on_session_disconnected
);
char *nn_controller_get_display_modes_json(NnControllerHandle *ctrl, uint32_t display_index);
char *nn_controller_set_display_mode_json(
    NnControllerHandle *ctrl,
    uint32_t display_index,
    uint32_t width,
    uint32_t height,
    uint32_t refresh_hz,
    bool restore_on_disconnect
);
int32_t nn_controller_set_stream_prefs(
    NnControllerHandle *ctrl,
    uint32_t max_fps,
    uint32_t max_bitrate_mbps,
    bool show_remote_cursor
);

/* 被控端实时连入会话管理、主控端 Parsec 风格实时网速/丢包遥测与自动更新平台解析 */
char *nn_host_active_sessions_json(NnHostHandle *host);
int32_t nn_host_disconnect_session(NnHostHandle *host, uint64_t session_id);
char *nn_controller_telemetry_json(NnControllerHandle *ctrl);
char *nn_update_check_urls_with_custom_json(const char *custom_url_or_null);
char *nn_parse_release_for_platform_json(
    const char *current_version,
    const char *release_json,
    const char *platform_key,
    const char *custom_mirror_or_null
);
char *nn_extract_sha256_for_file(const char *sums_text, const char *filename);

/* ---- PROTOCOL_MINOR >= 2 增量 C-ABI（4K 144Hz / 500 Mbps / HDR10 / 4:4:4 / 确认式 Host） ---- */
typedef struct {
    uint64_t capture_id;
    uint8_t scope_kind;
    uint64_t target_id;
    uint8_t codec;
    uint8_t color_space;
    uint32_t max_width;
    uint32_t max_height;
    uint32_t max_fps;
    uint32_t max_bitrate_mbps;
    bool show_remote_cursor;
} NnCaptureSpecC;

typedef struct {
    bool hdr_active;
    uint16_t sdr_white_nits;
    uint16_t max_luminance_nits;
} NnTargetDisplayStateC;

typedef struct {
    void *user_ctx;
    int32_t (*prepare_capture)(void *ctx, const NnCaptureSpecC *spec);
    void (*cancel_prepared_capture)(void *ctx, uint64_t capture_id);
    void (*activate_capture)(void *ctx, const NnCaptureSpecC *spec);
    void (*on_target_bitrate)(void *ctx, uint64_t capture_id, uint32_t bitrate_bps, uint8_t fec_redundancy_pct);
    void (*query_display_state)(void *ctx, uint8_t scope_kind, uint64_t target_id, NnTargetDisplayStateC *out_state);
} NnHostVideoCallbacksV2;

#if defined(__APPLE__)
NnHostHandle *nn_host_start_v2(
    NnRuntimeHandle *rt,
    const char *data_dir,
    uint8_t policy_code,
    const char *relay_url_or_null,
    uint16_t udp_port,
    const char *caps_json,
    NnHostCallbacksC callbacks,
    const NnHostVideoCallbacksV2 *video_v2_or_null
) __attribute__((weak_import));

int32_t nn_host_notify_display_color_change_v1(
    NnHostHandle *host,
    uint8_t scope_kind,
    uint64_t target_id,
    bool hdr_active,
    uint16_t sdr_white_nits,
    uint16_t max_luminance_nits
) __attribute__((weak_import));

NnControllerHandle *nn_controller_connect_ticket_v2(
    NnRuntimeHandle *rt,
    const char *data_dir,
    uint8_t policy_code,
    const char *relay_url_or_null,
    const char *ticket_str,
    const char *client_label,
    const char *caps_json,
    NnControllerCallbacksC callbacks
) __attribute__((weak_import));

NnControllerHandle *nn_controller_connect_persisted_v2(
    NnRuntimeHandle *rt,
    const char *data_dir,
    uint8_t policy_code,
    const char *relay_url_or_null,
    const char *host_endpoint_id,
    const char *client_label,
    const char *caps_json,
    NnControllerCallbacksC callbacks
) __attribute__((weak_import));

int32_t nn_controller_set_stream_prefs_v2(
    NnControllerHandle *ctrl,
    uint32_t max_fps,
    uint32_t max_bitrate_mbps,
    bool show_remote_cursor,
    bool prefer_444,
    bool prefer_hdr
) __attribute__((weak_import));

int32_t nn_controller_report_decode_failure_v1(
    NnControllerHandle *ctrl,
    uint64_t window_epoch,
    uint32_t failed_codec_config_gen,
    uint8_t failed_codec
) __attribute__((weak_import));

static inline bool nn_has_v2_abi(void) {
    return nn_controller_connect_ticket_v2 != NULL
        && nn_controller_connect_persisted_v2 != NULL
        && nn_controller_set_stream_prefs_v2 != NULL
        && nn_controller_report_decode_failure_v1 != NULL
        && nn_host_start_v2 != NULL;
}
#else
NnHostHandle *nn_host_start_v2(
    NnRuntimeHandle *rt,
    const char *data_dir,
    uint8_t policy_code,
    const char *relay_url_or_null,
    uint16_t udp_port,
    const char *caps_json,
    NnHostCallbacksC callbacks,
    const NnHostVideoCallbacksV2 *video_v2_or_null
);
int32_t nn_host_notify_display_color_change_v1(
    NnHostHandle *host,
    uint8_t scope_kind,
    uint64_t target_id,
    bool hdr_active,
    uint16_t sdr_white_nits,
    uint16_t max_luminance_nits
);
NnControllerHandle *nn_controller_connect_ticket_v2(
    NnRuntimeHandle *rt,
    const char *data_dir,
    uint8_t policy_code,
    const char *relay_url_or_null,
    const char *ticket_str,
    const char *client_label,
    const char *caps_json,
    NnControllerCallbacksC callbacks
);
NnControllerHandle *nn_controller_connect_persisted_v2(
    NnRuntimeHandle *rt,
    const char *data_dir,
    uint8_t policy_code,
    const char *relay_url_or_null,
    const char *host_endpoint_id,
    const char *client_label,
    const char *caps_json,
    NnControllerCallbacksC callbacks
);
int32_t nn_controller_set_stream_prefs_v2(
    NnControllerHandle *ctrl,
    uint32_t max_fps,
    uint32_t max_bitrate_mbps,
    bool show_remote_cursor,
    bool prefer_444,
    bool prefer_hdr
);
int32_t nn_controller_report_decode_failure_v1(
    NnControllerHandle *ctrl,
    uint64_t window_epoch,
    uint32_t failed_codec_config_gen,
    uint8_t failed_codec
);
#endif

#ifdef __cplusplus
}
#endif

#endif /* NN_CORE_H */
