//! Runtime-loaded VDPAU + libX11 library handles.
//!
//! Loaded once via `OnceLock` on first use and cached for the process
//! lifetime. If the dlopen fails the cache stores the error so
//! subsequent calls don't repeatedly hammer the dynamic linker.
//!
//! Libraries needed for the bridge:
//!
//! | Library         | Purpose                                            |
//! |-----------------|----------------------------------------------------|
//! | libvdpau.so.1   | VDPAU dispatch (`vdp_device_create_x11`)           |
//! | libX11.so.6     | X server connection (`XOpenDisplay`, …)            |
//!
//! VDPAU's bootstrap is a single symbol — `vdp_device_create_x11`. It
//! returns a `VdpDevice` plus a pointer to a `VdpGetProcAddress`
//! function. Every other VDPAU function (decoder query, decode,
//! mixer, output surface, …) is reached through that GetProcAddress
//! indexed by `VdpFuncId` constants. We resolve the post-bootstrap
//! entries lazily in `device.rs`.
//!
//! # Style note
//!
//! Type aliases and constants in this module are spelled exactly as
//! they appear in `<vdpau/vdpau.h>` and `<X11/Xlib.h>` (snake-cased
//! at the macro level, kept verbatim where they're already snake).
//! Those headers are platform vendor headers and may be referenced
//! freely under the workspace's clean-room policy — they're the
//! equivalent of `<stdio.h>`.

use crate::device::VdpError;
use dlsym::{Bindings, Library};
use std::ffi::c_void;
use std::sync::OnceLock;

// ─────────────────────────── opaque VDPAU types ──────────────────────────────

/// VDPAU device handle. 32-bit opaque ID populated by
/// `vdp_device_create_x11`.
pub type VdpDevice = u32;

/// VDPAU decoder handle. 32-bit opaque ID returned by
/// `VdpDecoderCreate` (resolved post-bootstrap via VdpGetProcAddress).
pub type VdpDecoder = u32;

/// VDPAU video surface handle. 32-bit opaque ID returned by
/// `VdpVideoSurfaceCreate`.
pub type VdpVideoSurface = u32;

/// VdpStatus — return code for almost every VDPAU entry point.
pub type VdpStatus = i32;

/// VdpFuncId — index into the dispatch table looked up via
/// `VdpGetProcAddress`. Each VDPAU function has a stable ID.
pub type VdpFuncId = u32;

/// VdpBool — `int` in the C header. `0` is false, non-zero true.
pub type VdpBool = i32;

/// VdpDecoderProfile — `uint32_t` in the C header. Identifies a
/// codec profile (H.264 High, HEVC Main, …).
pub type VdpDecoderProfile = u32;

/// VdpChromaType — `uint32_t` in the C header. Identifies a chroma
/// subsampling pattern for a `VdpVideoSurface`.
pub type VdpChromaType = u32;

/// VdpYCbCrFormat — `uint32_t` in the C header. Identifies a YCbCr
/// pixel layout used for `VdpVideoSurfaceGetBitsYCbCr` /
/// `VdpVideoSurfacePutBitsYCbCr`.
pub type VdpYCbCrFormat = u32;

/// Success status: `VDP_STATUS_OK == 0`.
pub const VDP_STATUS_OK: VdpStatus = 0;

/// Sentinel value used in VDPAU "reference frame" slots that are
/// unused. Defined as `0xffffffffU` in the C header.
pub const VDP_INVALID_HANDLE: u32 = 0xffff_ffff;

/// Required value for `VdpBitstreamBuffer::struct_version`.
pub const VDP_BITSTREAM_BUFFER_VERSION: u32 = 0;

// ─────────────────────────── VDPAU function IDs ──────────────────────────────
//
// Stable ABI constants from `<vdpau/vdpau.h>`. The full list is huge;
// we expose the subset Round 2 needs.

pub const VDP_FUNC_ID_GET_API_VERSION: VdpFuncId = 2;
pub const VDP_FUNC_ID_GET_INFORMATION_STRING: VdpFuncId = 4;
pub const VDP_FUNC_ID_DEVICE_DESTROY: VdpFuncId = 5;
pub const VDP_FUNC_ID_VIDEO_SURFACE_QUERY_CAPABILITIES: VdpFuncId = 7;
pub const VDP_FUNC_ID_VIDEO_SURFACE_CREATE: VdpFuncId = 9;
pub const VDP_FUNC_ID_VIDEO_SURFACE_DESTROY: VdpFuncId = 10;
pub const VDP_FUNC_ID_VIDEO_SURFACE_GET_BITS_Y_CB_CR: VdpFuncId = 12;
pub const VDP_FUNC_ID_DECODER_QUERY_CAPABILITIES: VdpFuncId = 36;
pub const VDP_FUNC_ID_DECODER_CREATE: VdpFuncId = 37;
pub const VDP_FUNC_ID_DECODER_DESTROY: VdpFuncId = 38;
pub const VDP_FUNC_ID_DECODER_RENDER: VdpFuncId = 40;

// ─────────────────────────── Chroma types ────────────────────────────────────
//
// `<vdpau/vdpau.h>` defines these as small integer enum values, not
// fourcc codes. We only carry the three "frame" types used by Round 3.
pub const VDP_CHROMA_TYPE_420: VdpChromaType = 0;
pub const VDP_CHROMA_TYPE_422: VdpChromaType = 1;
pub const VDP_CHROMA_TYPE_444: VdpChromaType = 2;

// ─────────────────────────── YCbCr formats ───────────────────────────────────
//
// Despite their fourcc-looking names these constants are integer enums
// in `<vdpau/vdpau.h>` (`VdpYCbCrFormat`). NV12 = 0, YV12 = 1, etc.
pub const VDP_YCBCR_FORMAT_NV12: VdpYCbCrFormat = 0;
pub const VDP_YCBCR_FORMAT_YV12: VdpYCbCrFormat = 1;
pub const VDP_YCBCR_FORMAT_UYVY: VdpYCbCrFormat = 2;
pub const VDP_YCBCR_FORMAT_YUYV: VdpYCbCrFormat = 3;
pub const VDP_YCBCR_FORMAT_Y8U8V8A8: VdpYCbCrFormat = 4;
pub const VDP_YCBCR_FORMAT_V8U8Y8A8: VdpYCbCrFormat = 5;

// ─────────────────────────── VDPAU decoder profiles ──────────────────────────

pub const VDP_DECODER_PROFILE_MPEG2_SIMPLE: VdpDecoderProfile = 1;
pub const VDP_DECODER_PROFILE_MPEG2_MAIN: VdpDecoderProfile = 2;
pub const VDP_DECODER_PROFILE_H264_BASELINE: VdpDecoderProfile = 6;
pub const VDP_DECODER_PROFILE_H264_MAIN: VdpDecoderProfile = 7;
pub const VDP_DECODER_PROFILE_H264_HIGH: VdpDecoderProfile = 8;
pub const VDP_DECODER_PROFILE_VC1_SIMPLE: VdpDecoderProfile = 9;
pub const VDP_DECODER_PROFILE_VC1_MAIN: VdpDecoderProfile = 10;
pub const VDP_DECODER_PROFILE_VC1_ADVANCED: VdpDecoderProfile = 11;
pub const VDP_DECODER_PROFILE_MPEG4_PART2_SP: VdpDecoderProfile = 12;
pub const VDP_DECODER_PROFILE_MPEG4_PART2_ASP: VdpDecoderProfile = 13;
pub const VDP_DECODER_PROFILE_H264_CONSTRAINED_BASELINE: VdpDecoderProfile = 22;
pub const VDP_DECODER_PROFILE_H264_EXTENDED: VdpDecoderProfile = 23;
pub const VDP_DECODER_PROFILE_H264_PROGRESSIVE_HIGH: VdpDecoderProfile = 24;
pub const VDP_DECODER_PROFILE_H264_CONSTRAINED_HIGH: VdpDecoderProfile = 25;
pub const VDP_DECODER_PROFILE_VP9_PROFILE_0: VdpDecoderProfile = 27;
pub const VDP_DECODER_PROFILE_VP9_PROFILE_1: VdpDecoderProfile = 28;
pub const VDP_DECODER_PROFILE_VP9_PROFILE_2: VdpDecoderProfile = 29;
pub const VDP_DECODER_PROFILE_VP9_PROFILE_3: VdpDecoderProfile = 30;
pub const VDP_DECODER_PROFILE_HEVC_MAIN: VdpDecoderProfile = 100;
pub const VDP_DECODER_PROFILE_HEVC_MAIN_10: VdpDecoderProfile = 101;
pub const VDP_DECODER_PROFILE_HEVC_MAIN_STILL: VdpDecoderProfile = 102;
pub const VDP_DECODER_PROFILE_HEVC_MAIN_12: VdpDecoderProfile = 103;
pub const VDP_DECODER_PROFILE_AV1_MAIN: VdpDecoderProfile = 107;
pub const VDP_DECODER_PROFILE_AV1_HIGH: VdpDecoderProfile = 108;
pub const VDP_DECODER_PROFILE_AV1_PROFESSIONAL: VdpDecoderProfile = 109;

// ─────────────────────────── VDPAU function pointer types ────────────────────

/// `VdpGetProcAddress` — the post-bootstrap entry-point table. Calling
/// `vdp_device_create_x11` writes back a pointer to this. Every other
/// VDPAU entry is resolved through it.
pub type VdpGetProcAddress = unsafe extern "C" fn(
    device: VdpDevice,
    function_id: VdpFuncId,
    function_pointer: *mut *mut c_void,
) -> VdpStatus;

/// `vdp_device_create_x11(display, screen, device_out, get_proc_address_out)`
/// — the only VDPAU symbol exported as a normal dynamic-linker entry.
/// `display` is an `XDisplay*` returned by `XOpenDisplay`.
///
/// Note on the last parameter: the C signature is
/// `VdpGetProcAddress ** get_proc_address` where `VdpGetProcAddress`
/// is a *function type* (not a pointer). So `VdpGetProcAddress *`
/// in C is a function pointer, and `VdpGetProcAddress **` is a
/// pointer to a function pointer. In Rust `VdpGetProcAddress` is
/// already an `unsafe extern "C" fn(...)` (a function pointer), so
/// the matching FFI type is `*mut VdpGetProcAddress`.
pub type FnVdpDeviceCreateX11 = unsafe extern "C" fn(
    display: *mut c_void,
    screen: i32,
    device: *mut VdpDevice,
    get_proc_address: *mut VdpGetProcAddress,
) -> VdpStatus;

/// `VdpGetApiVersion(*api_version_out)` — resolved via VdpGetProcAddress.
pub type FnVdpGetApiVersion = unsafe extern "C" fn(api_version: *mut u32) -> VdpStatus;

/// `VdpGetInformationString(*info_string_out)` — resolved via VdpGetProcAddress.
/// The returned C string is statically allocated; do not free.
pub type FnVdpGetInformationString =
    unsafe extern "C" fn(information_string: *mut *const std::os::raw::c_char) -> VdpStatus;

/// `VdpDeviceDestroy(device)` — resolved via VdpGetProcAddress.
pub type FnVdpDeviceDestroy = unsafe extern "C" fn(device: VdpDevice) -> VdpStatus;

/// `VdpDecoderQueryCapabilities(device, profile, *is_supported_out,
/// *max_level_out, *max_macroblocks_out, *max_width_out,
/// *max_height_out)` — resolved via VdpGetProcAddress.
pub type FnVdpDecoderQueryCapabilities = unsafe extern "C" fn(
    device: VdpDevice,
    profile: VdpDecoderProfile,
    is_supported: *mut VdpBool,
    max_level: *mut u32,
    max_macroblocks: *mut u32,
    max_width: *mut u32,
    max_height: *mut u32,
) -> VdpStatus;

/// `VdpVideoSurfaceCreate(device, chroma_type, width, height, *surface_out)`
/// — resolved via VdpGetProcAddress.
pub type FnVdpVideoSurfaceCreate = unsafe extern "C" fn(
    device: VdpDevice,
    chroma_type: VdpChromaType,
    width: u32,
    height: u32,
    surface: *mut VdpVideoSurface,
) -> VdpStatus;

/// `VdpVideoSurfaceDestroy(surface)` — resolved via VdpGetProcAddress.
pub type FnVdpVideoSurfaceDestroy = unsafe extern "C" fn(surface: VdpVideoSurface) -> VdpStatus;

/// `VdpVideoSurfaceGetBitsYCbCr(surface, dest_format, dest_data, dest_pitches)`
/// — resolved via VdpGetProcAddress. `dest_data` is an array of
/// `void*` per plane and `dest_pitches` is a parallel `uint32_t`
/// array; the count of entries depends on `dest_format` (NV12 → 2,
/// YV12 → 3, packed formats → 1).
pub type FnVdpVideoSurfaceGetBitsYCbCr = unsafe extern "C" fn(
    surface: VdpVideoSurface,
    destination_ycbcr_format: VdpYCbCrFormat,
    destination_data: *const *mut c_void,
    destination_pitches: *const u32,
) -> VdpStatus;

/// `VdpDecoderCreate(device, profile, width, height, max_references, *decoder_out)`
/// — resolved via VdpGetProcAddress.
pub type FnVdpDecoderCreate = unsafe extern "C" fn(
    device: VdpDevice,
    profile: VdpDecoderProfile,
    width: u32,
    height: u32,
    max_references: u32,
    decoder: *mut VdpDecoder,
) -> VdpStatus;

/// `VdpDecoderDestroy(decoder)` — resolved via VdpGetProcAddress.
pub type FnVdpDecoderDestroy = unsafe extern "C" fn(decoder: VdpDecoder) -> VdpStatus;

/// `VdpDecoderRender(decoder, target_surface, picture_info,
/// bitstream_buffer_count, bitstream_buffers)` — resolved via
/// VdpGetProcAddress. `picture_info` points to a codec-specific
/// struct (e.g. `VdpPictureInfoH264`) whose layout matches the
/// profile the decoder was created with.
pub type FnVdpDecoderRender = unsafe extern "C" fn(
    decoder: VdpDecoder,
    target: VdpVideoSurface,
    picture_info: *const c_void,
    bitstream_buffer_count: u32,
    bitstream_buffers: *const VdpBitstreamBuffer,
) -> VdpStatus;

// ─────────────────────────── Bitstream buffer ────────────────────────────────

/// Application data buffer containing compressed video bitstream
/// data. Layout matches `VdpBitstreamBuffer` in `<vdpau/vdpau.h>`:
/// three fields, no implicit padding on either ILP32 or LP64
/// (4-byte struct_version + 8-byte pointer + 4-byte length, total 16
/// or 24 bytes depending on pointer width).
///
/// `struct_version` must be `VDP_BITSTREAM_BUFFER_VERSION` (== 0).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VdpBitstreamBuffer {
    pub struct_version: u32,
    pub bitstream: *const c_void,
    pub bitstream_bytes: u32,
}

// ─────────────────────────── H.264 picture info ──────────────────────────────

/// One slot in `VdpPictureInfoH264::referenceFrames`. Fields copied
/// verbatim from `<vdpau/vdpau.h>`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VdpReferenceFrameH264 {
    /// Surface that holds the reference frame, or `VDP_INVALID_HANDLE`.
    pub surface: VdpVideoSurface,
    /// Long term reference flag (else short term).
    pub is_long_term: VdpBool,
    /// Whether the top field is a reference.
    pub top_is_reference: VdpBool,
    /// Whether the bottom field is a reference.
    pub bottom_is_reference: VdpBool,
    /// `[0]` = top, `[1]` = bottom.
    pub field_order_cnt: [i32; 2],
    /// `frame_num` for short-term refs / `LongTermPicNum` for long-term.
    pub frame_idx: u16,
}

/// Picture-parameter struct passed to `VdpDecoderRender` when the
/// decoder profile is one of the H.264 (non-444) profiles. Layout
/// copied verbatim from `<vdpau/vdpau.h>` `VdpPictureInfoH264`.
///
/// **Note**: the `referenceFrames` array trails 16 entries even when
/// the active DPB is smaller — unused slots must have
/// `surface = VDP_INVALID_HANDLE`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VdpPictureInfoH264 {
    pub slice_count: u32,
    pub field_order_cnt: [i32; 2],
    pub is_reference: VdpBool,

    pub frame_num: u16,
    pub field_pic_flag: u8,
    pub bottom_field_flag: u8,
    pub num_ref_frames: u8,
    pub mb_adaptive_frame_field_flag: u8,
    pub constrained_intra_pred_flag: u8,
    pub weighted_pred_flag: u8,
    pub weighted_bipred_idc: u8,
    pub frame_mbs_only_flag: u8,
    pub transform_8x8_mode_flag: u8,
    pub chroma_qp_index_offset: i8,
    pub second_chroma_qp_index_offset: i8,
    pub pic_init_qp_minus26: i8,
    pub num_ref_idx_l0_active_minus1: u8,
    pub num_ref_idx_l1_active_minus1: u8,
    pub log2_max_frame_num_minus4: u8,
    pub pic_order_cnt_type: u8,
    pub log2_max_pic_order_cnt_lsb_minus4: u8,
    pub delta_pic_order_always_zero_flag: u8,
    pub direct_8x8_inference_flag: u8,
    pub entropy_coding_mode_flag: u8,
    pub pic_order_present_flag: u8,
    pub deblocking_filter_control_present_flag: u8,
    pub redundant_pic_cnt_present_flag: u8,

    /// 4x4 scaling lists, raster order.
    pub scaling_lists_4x4: [[u8; 16]; 6],
    /// 8x8 scaling lists, raster order.
    pub scaling_lists_8x8: [[u8; 64]; 2],

    /// 16-entry DPB, unused slots set to `VDP_INVALID_HANDLE`.
    pub reference_frames: [VdpReferenceFrameH264; 16],
}

// ─────────────────────────── MPEG-1/2 picture info ──────────────────────────

/// Picture-parameter struct passed to `VdpDecoderRender` when the
/// decoder profile is one of the MPEG-1 / MPEG-2 profiles. Layout
/// copied verbatim from `<vdpau/vdpau.h>` `VdpPictureInfoMPEG1Or2`.
///
/// The struct ends with the two 64-byte quantizer matrices, in raster
/// order. Decoders are required to fill both even when the bitstream
/// did not transmit them — they default to the spec's "default"
/// matrices.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VdpPictureInfoMPEG1Or2 {
    pub forward_reference: VdpVideoSurface,
    pub backward_reference: VdpVideoSurface,
    pub slice_count: u32,

    pub picture_structure: u8,
    pub picture_coding_type: u8,
    pub intra_dc_precision: u8,
    pub frame_pred_frame_dct: u8,
    pub concealment_motion_vectors: u8,
    pub intra_vlc_format: u8,
    pub alternate_scan: u8,
    pub q_scale_type: u8,
    pub top_field_first: u8,
    pub full_pel_forward_vector: u8,
    pub full_pel_backward_vector: u8,
    pub f_code: [[u8; 2]; 2],
    pub intra_quantizer_matrix: [u8; 64],
    pub non_intra_quantizer_matrix: [u8; 64],
}

// ─────────────────────────── HEVC picture info ───────────────────────────────

/// Picture-parameter struct passed to `VdpDecoderRender` when the
/// decoder profile is one of the HEVC profiles. Layout copied verbatim
/// from `<vdpau/vdpau.h>` `VdpPictureInfoHEVC`.
///
/// The struct is large because it encodes most of HEVC's VPS+SPS+PPS
/// parameters plus per-slice RPS state. For an IDR-only minimal decode
/// most of the fields can be zero, but the layout must match the
/// vendor header byte-for-byte.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VdpPictureInfoHEVC {
    // Sequence Parameter Set
    pub chroma_format_idc: u8,
    pub separate_colour_plane_flag: u8,
    pub pic_width_in_luma_samples: u32,
    pub pic_height_in_luma_samples: u32,
    pub bit_depth_luma_minus8: u8,
    pub bit_depth_chroma_minus8: u8,
    pub log2_max_pic_order_cnt_lsb_minus4: u8,
    pub sps_max_dec_pic_buffering_minus1: u8,
    pub log2_min_luma_coding_block_size_minus3: u8,
    pub log2_diff_max_min_luma_coding_block_size: u8,
    pub log2_min_transform_block_size_minus2: u8,
    pub log2_diff_max_min_transform_block_size: u8,
    pub max_transform_hierarchy_depth_inter: u8,
    pub max_transform_hierarchy_depth_intra: u8,
    pub scaling_list_enabled_flag: u8,
    pub scaling_list_4x4: [[u8; 16]; 6],
    pub scaling_list_8x8: [[u8; 64]; 6],
    pub scaling_list_16x16: [[u8; 64]; 6],
    pub scaling_list_32x32: [[u8; 64]; 2],
    pub scaling_list_dc_coeff_16x16: [u8; 6],
    pub scaling_list_dc_coeff_32x32: [u8; 2],
    pub amp_enabled_flag: u8,
    pub sample_adaptive_offset_enabled_flag: u8,
    pub pcm_enabled_flag: u8,
    pub pcm_sample_bit_depth_luma_minus1: u8,
    pub pcm_sample_bit_depth_chroma_minus1: u8,
    pub log2_min_pcm_luma_coding_block_size_minus3: u8,
    pub log2_diff_max_min_pcm_luma_coding_block_size: u8,
    pub pcm_loop_filter_disabled_flag: u8,
    pub num_short_term_ref_pic_sets: u8,
    pub long_term_ref_pics_present_flag: u8,
    pub num_long_term_ref_pics_sps: u8,
    pub sps_temporal_mvp_enabled_flag: u8,
    pub strong_intra_smoothing_enabled_flag: u8,

    // Picture Parameter Set
    pub dependent_slice_segments_enabled_flag: u8,
    pub output_flag_present_flag: u8,
    pub num_extra_slice_header_bits: u8,
    pub sign_data_hiding_enabled_flag: u8,
    pub cabac_init_present_flag: u8,
    pub num_ref_idx_l0_default_active_minus1: u8,
    pub num_ref_idx_l1_default_active_minus1: u8,
    pub init_qp_minus26: i8,
    pub constrained_intra_pred_flag: u8,
    pub transform_skip_enabled_flag: u8,
    pub cu_qp_delta_enabled_flag: u8,
    pub diff_cu_qp_delta_depth: u8,
    pub pps_cb_qp_offset: i8,
    pub pps_cr_qp_offset: i8,
    pub pps_slice_chroma_qp_offsets_present_flag: u8,
    pub weighted_pred_flag: u8,
    pub weighted_bipred_flag: u8,
    pub transquant_bypass_enabled_flag: u8,
    pub tiles_enabled_flag: u8,
    pub entropy_coding_sync_enabled_flag: u8,
    pub num_tile_columns_minus1: u8,
    pub num_tile_rows_minus1: u8,
    pub uniform_spacing_flag: u8,
    pub column_width_minus1: [u16; 20],
    pub row_height_minus1: [u16; 22],
    pub loop_filter_across_tiles_enabled_flag: u8,
    pub pps_loop_filter_across_slices_enabled_flag: u8,
    pub deblocking_filter_control_present_flag: u8,
    pub deblocking_filter_override_enabled_flag: u8,
    pub pps_deblocking_filter_disabled_flag: u8,
    pub pps_beta_offset_div2: i8,
    pub pps_tc_offset_div2: i8,
    pub lists_modification_present_flag: u8,
    pub log2_parallel_merge_level_minus2: u8,
    pub slice_segment_header_extension_present_flag: u8,

    // Slice Segment Header
    pub idr_pic_flag: u8,
    pub rap_pic_flag: u8,
    pub curr_rps_idx: u8,
    pub num_poc_total_curr: u32,
    pub num_delta_pocs_of_ref_rps_idx: u32,
    pub num_short_term_picture_slice_header_bits: u32,
    pub num_long_term_picture_slice_header_bits: u32,

    // Slice Decoding Process - Picture Order Count
    pub curr_pic_order_cnt_val: i32,

    // Slice Decoding Process - Reference Picture Sets
    pub ref_pics: [VdpVideoSurface; 16],
    pub pic_order_cnt_val: [i32; 16],
    pub is_long_term: [u8; 16],
    pub num_poc_st_curr_before: u8,
    pub num_poc_st_curr_after: u8,
    pub num_poc_lt_curr: u8,
    pub ref_pic_set_st_curr_before: [u8; 8],
    pub ref_pic_set_st_curr_after: [u8; 8],
    pub ref_pic_set_lt_curr: [u8; 8],
}

// ─────────────────────────── VP9 picture info ────────────────────────────────

/// Picture-parameter struct passed to `VdpDecoderRender` when the
/// decoder profile is one of the VP9 profiles. Layout copied verbatim
/// from `<vdpau/vdpau.h>` `VdpPictureInfoVP9`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VdpPictureInfoVP9 {
    pub width: u32,
    pub height: u32,

    // Frame Indices
    pub last_reference: VdpVideoSurface,
    pub golden_reference: VdpVideoSurface,
    pub alt_reference: VdpVideoSurface,

    pub color_space: u8,

    pub profile: u16,
    pub frame_context_idx: u16,
    pub key_frame: u16,
    pub show_frame: u16,
    pub error_resilient: u16,
    pub frame_parallel_decoding: u16,
    pub sub_sampling_x: u16,
    pub sub_sampling_y: u16,
    pub intra_only: u16,
    pub allow_high_precision_mv: u16,
    pub refresh_entropy_probs: u16,

    pub ref_frame_sign_bias: [u8; 4],

    pub bit_depth_minus8_luma: u8,
    pub bit_depth_minus8_chroma: u8,
    pub loop_filter_level: u8,
    pub loop_filter_sharpness: u8,

    pub mode_ref_lf_enabled: u8,
    pub log2_tile_columns: u8,
    pub log2_tile_rows: u8,

    pub segment_enabled: u8,
    pub segment_map_update: u8,
    pub segment_map_temporal_update: u8,
    pub segment_feature_mode: u8,

    pub segment_feature_enable: [[u8; 4]; 8],
    pub segment_feature_data: [[i16; 4]; 8],
    pub mb_segment_tree_probs: [u8; 7],
    pub segment_pred_probs: [u8; 3],
    pub reserved_segment_16_bits: [u8; 2],

    pub qp_y_ac: i32,
    pub qp_y_dc: i32,
    pub qp_ch_dc: i32,
    pub qp_ch_ac: i32,

    pub active_ref_idx: [u32; 3],
    pub reset_frame_context: u32,
    pub mcomp_filter_type: u32,
    pub mb_ref_lf_delta: [u32; 4],
    pub mb_mode_lf_delta: [u32; 2],
    pub uncompressed_header_size: u32,
    pub compressed_header_size: u32,
}

// ─────────────────────────── X11 opaque types ────────────────────────────────

/// `Display*` from libX11. Opaque pointer; we never deref the struct.
pub type XDisplay = c_void;

// ─────────────────────────── X11 function pointer types ──────────────────────

/// `XOpenDisplay(display_name)` — connects to the X server. Returns
/// NULL on failure. `display_name` may be NULL, in which case the
/// `$DISPLAY` env var is consulted (we always pass an explicit C
/// string from Rust).
pub type FnXOpenDisplay = unsafe extern "C" fn(display_name: *const u8) -> *mut XDisplay;

/// `XCloseDisplay(display)` — closes the X connection.
pub type FnXCloseDisplay = unsafe extern "C" fn(display: *mut XDisplay) -> i32;

/// `XDefaultScreen(display)` — returns the default screen index for a
/// display.
pub type FnXDefaultScreen = unsafe extern "C" fn(display: *mut XDisplay) -> i32;

// ─────────────────────────── Vtables ─────────────────────────────────────────

dlsym::library! {
    /// The bootstrap symbol set of `libvdpau.so.1` — exactly one
    /// symbol, [`FnVdpDeviceCreateX11`]. Everything else VDPAU offers
    /// is reached through the `VdpGetProcAddress` pointer it writes
    /// back (see `device.rs`), not through the dynamic linker.
    ///
    /// Owns the `Library` handle, so the resolved address can never
    /// outlive the mapping.
    pub struct LibVdpau {
        unsafe extern "C" {
            /// `vdp_device_create_x11(display, screen, device_out,
            /// get_proc_address_out)`. Callers are responsible for the
            /// FFI invariants (live `XDisplay*`, writable out slots,
            /// `VdpStatus` checking).
            pub fn vdp_device_create_x11(
                display: *mut c_void,
                screen: i32,
                device: *mut VdpDevice,
                get_proc_address: *mut VdpGetProcAddress,
            ) -> VdpStatus;
        }
    }
}

dlsym::library! {
    /// The libX11 entry points needed to obtain (and release) a
    /// `Display*` for `vdp_device_create_x11`. Method names are the
    /// crate's snake_case spellings; `#[link_name]` carries the real
    /// Xlib symbol.
    pub struct LibX11 {
        unsafe extern "C" {
            /// Initialise Xlib for concurrent connections before opening any.
            #[link_name = "XInitThreads"]
            pub fn x_init_threads() -> i32;
            /// `XOpenDisplay(display_name)` — see [`FnXOpenDisplay`].
            #[link_name = "XOpenDisplay"]
            pub fn x_open_display(display_name: *const u8) -> *mut XDisplay;
            /// `XCloseDisplay(display)` — see [`FnXCloseDisplay`].
            #[link_name = "XCloseDisplay"]
            pub fn x_close_display(display: *mut XDisplay) -> i32;
            /// `XDefaultScreen(display)` — see [`FnXDefaultScreen`].
            #[link_name = "XDefaultScreen"]
            pub fn x_default_screen(display: *mut XDisplay) -> i32;
        }
    }
}

/// Resolved bootstrap VDPAU symbol set (currently exactly one symbol —
/// `vdp_device_create_x11`) plus the libX11 entry points needed to
/// obtain a `Display*`.
///
/// Every method on the two bindings is `unsafe extern "C"` — callers
/// are responsible for the FFI invariants (correct argument types,
/// device lifetime, `VdpStatus` checking). The bindings own their
/// `Library` handles, keeping both mappings alive for as long as the
/// vtable is.
pub struct Vtable {
    /// VDPAU bootstrap.
    pub vdpau: LibVdpau,
    /// X11 connection management.
    pub x11: LibX11,
}

/// Smoke-test wrapper used by tests + by the pre-flight load check
/// in `register()`. Holds the raw `Library` handles so callers can
/// assert that dlopen succeeded without paying the full dlsym tour.
pub struct FrameworkSmoke {
    pub libvdpau: Library,
    pub libx11: Library,
}

// ─────────────────────────── Caches ──────────────────────────────────────────

static VTABLE: OnceLock<Result<Vtable, String>> = OnceLock::new();
static FRAMEWORK: OnceLock<Result<FrameworkSmoke, String>> = OnceLock::new();

/// Get (or load) the fully-resolved vtable. Returns the cached `Err`
/// if a previous load attempt failed.
pub fn vtable() -> Result<&'static Vtable, &'static str> {
    VTABLE
        .get_or_init(load_vtable)
        .as_ref()
        .map_err(|s| s.as_str())
}

/// Cheap framework-load check used by `register()`. Resolves the
/// libraries but does no dlsym work.
pub fn framework() -> Result<&'static FrameworkSmoke, &'static str> {
    FRAMEWORK
        .get_or_init(load_smoke)
        .as_ref()
        .map_err(|s| s.as_str())
}

fn load_smoke() -> Result<FrameworkSmoke, String> {
    Ok(FrameworkSmoke {
        libvdpau: open(LIBVDPAU)?,
        libx11: open(LIBX11)?,
    })
}

/// Soname of the VDPAU dispatch library.
const LIBVDPAU: &str = "libvdpau.so.1";
/// Soname of Xlib.
const LIBX11: &str = "libX11.so.6";

fn load_vtable() -> Result<Vtable, String> {
    // `Bindings::load` resolves every declared symbol up front and
    // fails (with the symbol's name) if one is missing.
    // SAFETY: the declarations above mirror the stable C ABI of
    // libvdpau.so.1 and libX11.so.6, and each `Bindings` struct owns the
    // library it resolved from, so the symbols never outlive it.
    let vdpau =
        unsafe { LibVdpau::load(open(LIBVDPAU)?) }.map_err(|e| format!("{LIBVDPAU}: {e}"))?;
    let x11 = unsafe { LibX11::load(open(LIBX11)?) }.map_err(|e| format!("{LIBX11}: {e}"))?;
    // OnceLock publishes this table only after Xlib is ready. Separate
    // Display connections can be opened by concurrent codec probes.
    // SAFETY: this is the bridge's first Xlib call and takes no arguments.
    if unsafe { x11.x_init_threads() } == 0 {
        return Err("XInitThreads failed".into());
    }
    Ok(Vtable { vdpau, x11 })
}

/// Makes a function pointer that libvdpau or its driver returned at run
/// time (`VdpGetProcAddress` and what it hands out) callable from this
/// program.
///
/// In a static fullrust binary such a raw pointer jumps straight into
/// foreign code with the program's own thread pointer and crashes;
/// [`Library::wrap`] routes it through the same trampoline as an exported
/// symbol. On other targets it returns `f` unchanged.
///
/// # Safety
///
/// `f` must be a function of type `F` that stays valid while libvdpau is
/// loaded; it stays loaded for the life of the process.
pub(crate) unsafe fn adopt<F: dlsym::SymbolType + Copy>(f: F) -> Result<F, VdpError> {
    let vt = vtable().map_err(VdpError::other)?;
    // SAFETY: forwarded to the caller; `vt` is `'static`.
    unsafe { vt.vdpau.library().wrap(f) }
        .map(|sym| unsafe { sym.into_inner() })
        .map_err(|e| VdpError::other(format!("VDPAU function pointer: {e}")))
}

fn open(path: &str) -> Result<Library, String> {
    // SAFETY: dlopen on a soname with no init callbacks; equivalent to
    // a normal program startup load.
    unsafe { Library::open(path) }.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// VDPAU vendor header defines `VdpPictureInfoMPEG1Or2` as a
    /// 156-byte struct; confirm our Rust mirror matches.
    #[test]
    fn vdp_picture_info_mpeg1or2_size_matches_header() {
        assert_eq!(std::mem::size_of::<VdpPictureInfoMPEG1Or2>(), 156);
    }

    /// Spot-check MPEG-1/2 field offsets against the C header.
    #[test]
    fn vdp_picture_info_mpeg1or2_offsets_match_header() {
        use std::mem::offset_of;
        assert_eq!(offset_of!(VdpPictureInfoMPEG1Or2, slice_count), 8);
        assert_eq!(offset_of!(VdpPictureInfoMPEG1Or2, picture_structure), 12);
        assert_eq!(offset_of!(VdpPictureInfoMPEG1Or2, f_code), 23);
        assert_eq!(
            offset_of!(VdpPictureInfoMPEG1Or2, intra_quantizer_matrix),
            27
        );
        assert_eq!(
            offset_of!(VdpPictureInfoMPEG1Or2, non_intra_quantizer_matrix),
            91
        );
    }

    /// VDPAU vendor header `<vdpau/vdpau.h>` defines `VdpPictureInfoHEVC`
    /// as a 1352-byte struct on this platform; confirm our Rust mirror
    /// matches byte-for-byte. Mismatch would corrupt every HEVC decode.
    #[test]
    fn vdp_picture_info_hevc_size_matches_header() {
        // 1352 measured from a tiny C program against
        // /usr/include/vdpau/vdpau.h on this host (NVIDIA).
        assert_eq!(std::mem::size_of::<VdpPictureInfoHEVC>(), 1352);
    }

    /// VDPAU vendor header defines `VdpPictureInfoVP9` as a 236-byte
    /// struct; confirm our Rust mirror matches.
    #[test]
    fn vdp_picture_info_vp9_size_matches_header() {
        assert_eq!(std::mem::size_of::<VdpPictureInfoVP9>(), 236);
    }

    /// Spot-check VP9 field offsets against the C header.
    #[test]
    fn vdp_picture_info_vp9_offsets_match_header() {
        use std::mem::offset_of;
        assert_eq!(offset_of!(VdpPictureInfoVP9, width), 0);
        assert_eq!(offset_of!(VdpPictureInfoVP9, height), 4);
        assert_eq!(offset_of!(VdpPictureInfoVP9, last_reference), 8);
        assert_eq!(offset_of!(VdpPictureInfoVP9, color_space), 20);
        assert_eq!(offset_of!(VdpPictureInfoVP9, profile), 22);
        assert_eq!(offset_of!(VdpPictureInfoVP9, frame_context_idx), 24);
        assert_eq!(offset_of!(VdpPictureInfoVP9, key_frame), 26);
        assert_eq!(offset_of!(VdpPictureInfoVP9, show_frame), 28);
        assert_eq!(offset_of!(VdpPictureInfoVP9, error_resilient), 30);
        assert_eq!(offset_of!(VdpPictureInfoVP9, ref_frame_sign_bias), 44);
        assert_eq!(offset_of!(VdpPictureInfoVP9, bit_depth_minus8_luma), 48);
        assert_eq!(offset_of!(VdpPictureInfoVP9, mode_ref_lf_enabled), 52);
        assert_eq!(offset_of!(VdpPictureInfoVP9, segment_enabled), 55);
        assert_eq!(offset_of!(VdpPictureInfoVP9, segment_feature_enable), 59);
        assert_eq!(offset_of!(VdpPictureInfoVP9, segment_feature_data), 92);
        assert_eq!(offset_of!(VdpPictureInfoVP9, mb_segment_tree_probs), 156);
        assert_eq!(offset_of!(VdpPictureInfoVP9, segment_pred_probs), 163);
        assert_eq!(offset_of!(VdpPictureInfoVP9, reserved_segment_16_bits), 166);
        assert_eq!(offset_of!(VdpPictureInfoVP9, qp_y_ac), 168);
        assert_eq!(offset_of!(VdpPictureInfoVP9, qp_y_dc), 172);
        assert_eq!(offset_of!(VdpPictureInfoVP9, qp_ch_dc), 176);
        assert_eq!(offset_of!(VdpPictureInfoVP9, qp_ch_ac), 180);
        assert_eq!(offset_of!(VdpPictureInfoVP9, active_ref_idx), 184);
        assert_eq!(offset_of!(VdpPictureInfoVP9, reset_frame_context), 196);
        assert_eq!(offset_of!(VdpPictureInfoVP9, mcomp_filter_type), 200);
        assert_eq!(offset_of!(VdpPictureInfoVP9, mb_ref_lf_delta), 204);
        assert_eq!(offset_of!(VdpPictureInfoVP9, mb_mode_lf_delta), 220);
        assert_eq!(offset_of!(VdpPictureInfoVP9, uncompressed_header_size), 228);
        assert_eq!(offset_of!(VdpPictureInfoVP9, compressed_header_size), 232);
    }

    /// Spot-check a handful of HEVC field offsets against the C header.
    /// Catches accidental field reorderings or padding insertions.
    #[test]
    fn vdp_picture_info_hevc_offsets_match_header() {
        use std::mem::offset_of;
        // Values measured from /usr/include/vdpau/vdpau.h on this host.
        assert_eq!(offset_of!(VdpPictureInfoHEVC, chroma_format_idc), 0);
        assert_eq!(offset_of!(VdpPictureInfoHEVC, pic_width_in_luma_samples), 4);
        assert_eq!(offset_of!(VdpPictureInfoHEVC, scaling_list_4x4), 23);
        assert_eq!(offset_of!(VdpPictureInfoHEVC, scaling_list_8x8), 119);
        assert_eq!(offset_of!(VdpPictureInfoHEVC, scaling_list_16x16), 503);
        assert_eq!(offset_of!(VdpPictureInfoHEVC, scaling_list_32x32), 887);
        assert_eq!(
            offset_of!(VdpPictureInfoHEVC, num_short_term_ref_pic_sets),
            1031
        );
        assert_eq!(offset_of!(VdpPictureInfoHEVC, column_width_minus1), 1060);
        assert_eq!(offset_of!(VdpPictureInfoHEVC, row_height_minus1), 1100);
        assert_eq!(offset_of!(VdpPictureInfoHEVC, idr_pic_flag), 1154);
        assert_eq!(offset_of!(VdpPictureInfoHEVC, curr_pic_order_cnt_val), 1176);
        assert_eq!(offset_of!(VdpPictureInfoHEVC, ref_pics), 1180);
        assert_eq!(offset_of!(VdpPictureInfoHEVC, pic_order_cnt_val), 1244);
        assert_eq!(offset_of!(VdpPictureInfoHEVC, ref_pic_set_lt_curr), 1343);
    }

    /// Smoke test: libvdpau.so.1 + libX11.so.6 on this machine load
    /// cleanly. Skip-friendly — CI runners without libvdpau / libX11
    /// `eprintln!` and return rather than fail.
    #[test]
    fn frameworks_load() {
        let fw = match framework() {
            Ok(fw) => fw,
            Err(e) => {
                eprintln!("oxideav-vdpau: framework unavailable, skipping: {e}");
                return;
            }
        };
        // Confirm the bootstrap entry point is present. The signature
        // is irrelevant here — the symbol is only looked up, never
        // called.
        let _: dlsym::Symbol<'_, unsafe extern "C" fn()> =
            unsafe { fw.libvdpau.get(c"vdp_device_create_x11") }
                .expect("vdp_device_create_x11 symbol");
        let _: dlsym::Symbol<'_, unsafe extern "C" fn()> =
            unsafe { fw.libx11.get(c"XOpenDisplay") }.expect("XOpenDisplay symbol");
    }

    /// Verify the vtable resolves all symbols. Skip-friendly when the
    /// framework can't be loaded (e.g. CI runner without libvdpau).
    #[test]
    fn vtable_resolves() {
        match vtable() {
            Ok(_) => {}
            Err(e) => {
                eprintln!("oxideav-vdpau: vtable unavailable, skipping: {e}");
            }
        }
    }
}
