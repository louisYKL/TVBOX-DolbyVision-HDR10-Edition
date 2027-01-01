use tvbox_media::hdr::{Confidence, Mode};

// android/data_space.h, not the similarly named limited-range BT.2020 constants.
pub const BT709: i32 = 281083904;
pub const BT2020_PQ: i32 = 163971072;
pub const BT2020_HLG: i32 = 168165376;

#[no_mangle]
pub extern "C" fn tvbox_hdr_dataspace(packed: u32, display_types: u32) -> i32 {
    let mode = (packed & 255) as u8;
    if (packed >> 8) & 255 != Confidence::Confirmed as u32
        || mode > 4
        || display_types & (1 << mode) == 0
    {
        return BT709;
    }
    if mode == Mode::Hlg as u8 {
        BT2020_HLG
    } else if [Mode::Hdr10, Mode::Hdr10Plus, Mode::DolbyVision]
        .iter()
        .any(|m| *m as u8 == mode)
    {
        BT2020_PQ
    } else {
        BT709
    }
}

/// NDK `AHdrMetadata_smpte2086` layout (RGB primaries, white point, nits).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Smpte2086 {
    pub primaries: [[f32; 2]; 3],
    pub white_point: [f32; 2],
    pub max_luminance: f32,
    pub min_luminance: f32,
}

/// NDK `AHdrMetadata_cta861_3` layout (nits).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cta8613 {
    pub max_content_light_level: f32,
    pub max_frame_average_light_level: f32,
}

pub fn surface_metadata(descriptor: &[u8]) -> Option<(Smpte2086, Cta8613)> {
    let metadata = tvbox_media::metadata::Mastering::android(descriptor)?;
    let xy = metadata
        .xy
        .map(|pair| pair.map(|value| f32::from(value) / 50_000.0));
    Some((
        Smpte2086 {
            primaries: [xy[0], xy[1], xy[2]],
            white_point: xy[3],
            max_luminance: f32::from(metadata.max_nits),
            min_luminance: f32::from(metadata.min_1e4_nits) / 10_000.0,
        },
        Cta8613 {
            max_content_light_level: f32::from(metadata.cll),
            max_frame_average_light_level: f32::from(metadata.fall),
        },
    ))
}

#[cfg(target_os = "android")]
pub mod android {
    use super::{Cta8613, Smpte2086, BT2020_HLG, BT2020_PQ, BT709};
    use std::ffi::c_void;

    #[link(name = "nativewindow")]
    extern "C" {
        fn ANativeWindow_setBuffersDataSpace(window: *mut c_void, space: i32) -> i32;
        fn ANativeWindow_getBuffersDataSpace(window: *mut c_void) -> i32;
    }

    // These public NDK APIs exist from API 29 (the application's minimum SDK).
    // The real symbol is setBufferDataSpace, NOT setDataSpace.
    #[link(name = "android")]
    extern "C" {
        fn ASurfaceTransaction_setBufferDataSpace(
            transaction: *mut c_void,
            surface: *mut c_void,
            space: i32,
        );
        fn ASurfaceTransaction_setHdrMetadata_smpte2086(
            transaction: *mut c_void,
            surface: *mut c_void,
            metadata: *mut Smpte2086,
        );
        fn ASurfaceTransaction_setHdrMetadata_cta861_3(
            transaction: *mut c_void,
            surface: *mut c_void,
            metadata: *mut Cta8613,
        );
    }

    /// # Safety
    /// `window` must be a referenced ANativeWindow for the entire call. This
    /// verifies the producer setting, not the physical HDMI output mode.
    #[no_mangle]
    pub unsafe extern "C" fn tvbox_hdr_set_window(window: *mut c_void, space: i32) -> bool {
        if window.is_null() {
            return false;
        }
        unsafe {
            if ANativeWindow_setBuffersDataSpace(window, space) == 0
                && ANativeWindow_getBuffersDataSpace(window) == space
            {
                return true;
            }
            ANativeWindow_setBuffersDataSpace(window, BT709);
        }
        false
    }

    /// Schedule a buffer dataspace on a caller-owned SurfaceControl transaction.
    /// Success means the command was submitted, not verified HDMI output.
    ///
    /// # Safety
    /// `transaction` and `surface_control` must be valid NDK `ASurfaceTransaction`
    /// and `ASurfaceControl` pointers for the duration of the call. Caller fences
    /// their playback generation and commits/releases the transaction.
    #[no_mangle]
    pub unsafe extern "C" fn tvbox_hdr_set_surface_transaction_dataspace(
        transaction: *mut c_void,
        surface_control: *mut c_void,
        space: i32,
    ) -> bool {
        if transaction.is_null() || surface_control.is_null() {
            return false;
        }
        // Keep the exported ABI defensive.  Passing an arbitrary dataspace to
        // SurfaceFlinger can make the surface negotiate an incompatible color
        // pipeline and has caused vendor specific black frames.  Only the
        // spaces produced by `tvbox_hdr_dataspace` are valid here.
        let validated = match space {
            BT709 | BT2020_PQ | BT2020_HLG => space,
            _ => BT709,
        };
        unsafe { ASurfaceTransaction_setBufferDataSpace(transaction, surface_control, validated) };
        validated == space
    }

    /// Set validated static metadata for confirmed/supported HDR, clearing both
    /// metadata blocks for SDR, unknown, unsupported or absent/invalid metadata.
    ///
    /// # Safety
    /// Same transaction/surface lifetime contract as above. A non-null descriptor
    /// points to `descriptor_len` readable bytes; only the 25-byte descriptor is used.
    #[no_mangle]
    pub unsafe extern "C" fn tvbox_hdr_set_surface_transaction_metadata(
        transaction: *mut c_void,
        surface: *mut c_void,
        packed: u32,
        display_types: u32,
        descriptor: *const u8,
        descriptor_len: usize,
    ) -> bool {
        if transaction.is_null() || surface.is_null() {
            return false;
        }
        let space = super::tvbox_hdr_dataspace(packed, display_types);
        let metadata = if space != BT709 && !descriptor.is_null() && descriptor_len == 25 {
            super::surface_metadata(unsafe { std::slice::from_raw_parts(descriptor, 25) })
        } else {
            None
        };
        unsafe {
            ASurfaceTransaction_setBufferDataSpace(transaction, surface, space);
            if let Some((mut mastering, mut content_light)) = metadata {
                ASurfaceTransaction_setHdrMetadata_smpte2086(transaction, surface, &mut mastering);
                ASurfaceTransaction_setHdrMetadata_cta861_3(
                    transaction,
                    surface,
                    &mut content_light,
                );
            } else {
                ASurfaceTransaction_setHdrMetadata_smpte2086(
                    transaction,
                    surface,
                    std::ptr::null_mut(),
                );
                ASurfaceTransaction_setHdrMetadata_cta861_3(
                    transaction,
                    surface,
                    std::ptr::null_mut(),
                );
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tvbox_media::hdr::{HdrDecision, Reason};
    #[test]
    fn converts_only_valid_mastering_metadata_to_ndk_units() {
        let mut descriptor = vec![0];
        for value in [
            34000u16, 16000, 13250, 34500, 7500, 3000, 15635, 16450, 1000, 1, 1000, 400,
        ] {
            descriptor.extend_from_slice(&value.to_le_bytes());
        }
        let (mastering, light) = surface_metadata(&descriptor).unwrap();
        assert!((mastering.primaries[0][0] - 0.68).abs() < 0.00001);
        assert_eq!(mastering.max_luminance, 1000.0);
        assert!((mastering.min_luminance - 0.0001).abs() < 0.000001);
        assert_eq!(light.max_content_light_level, 1000.0);
        assert_eq!(light.max_frame_average_light_level, 400.0);
        assert_eq!(std::mem::size_of::<Smpte2086>(), 40);
        assert_eq!(std::mem::size_of::<Cta8613>(), 8);
        for length in 0..25 {
            assert!(surface_metadata(&descriptor[..length]).is_none());
        }
        assert!(surface_metadata(&[0; 25]).is_none());
    }

    #[test]
    fn exact_hdmi_type_and_confirmed_decision_required() {
        for mode in [
            Mode::Unknown,
            Mode::Sdr,
            Mode::DolbyVision,
            Mode::Hdr10,
            Mode::Hlg,
            Mode::Hdr10Plus,
        ] {
            let mut d = HdrDecision {
                playback_generation: 42,
                track: 1,
                mode,
                confidence: Confidence::Confirmed,
                reason: Reason::Transfer,
                sources: 2,
            };
            for caps in 0..32 {
                let expected = if d.required_capability() & caps == 0 {
                    BT709
                } else if mode == Mode::Hlg {
                    BT2020_HLG
                } else {
                    BT2020_PQ
                };
                assert_eq!(tvbox_hdr_dataspace(d.packed(), caps), expected);
            }
            d.confidence = Confidence::Conflict;
            assert_eq!(tvbox_hdr_dataspace(d.packed(), u32::MAX), BT709);
        }
    }
}
