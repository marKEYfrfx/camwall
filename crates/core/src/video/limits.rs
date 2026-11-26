use crate::config::Codec;

/// Whether the Pi's hardware decoder can handle a main stream of this size
/// (either orientation).
pub fn main_stream_supported(codec: Codec, width: u32, height: u32) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    let (max_long, max_short) = match codec {
        Codec::H264 => (1920, 1088),
        Codec::H265 => (4096, 2304),
    };
    (width <= max_long && height <= max_short) || (width <= max_short && height <= max_long)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Codec;

    #[test]
    fn decoder_limits() {
        assert!(main_stream_supported(Codec::H264, 1920, 1080));
        assert!(main_stream_supported(Codec::H264, 1920, 1088));
        assert!(!main_stream_supported(Codec::H264, 2560, 1440));
        assert!(main_stream_supported(Codec::H265, 3840, 2160));
        assert!(!main_stream_supported(Codec::H265, 4096, 3000));
    }
    #[test]
    fn portrait_is_supported() {
        assert!(main_stream_supported(Codec::H264, 1080, 1920));
        assert!(!main_stream_supported(Codec::H264, 1440, 2560));
    }
    #[test]
    fn zero_dimension_is_unsupported() {
        assert!(!main_stream_supported(Codec::H264, 0, 0));
        assert!(!main_stream_supported(Codec::H265, 0, 1080));
    }
}
