/// Maps a coordinate in the model's image to a monitor coordinate.
///
/// The calculation uses i128 so malformed model coordinates cannot overflow
/// before the final checked conversion to the platform input type.
pub fn scale_coordinate(value: i64, origin: i32, model_size: u32, screen_size: u32) -> Option<i32> {
    if value < 0 || value >= model_size as i64 || model_size == 0 || screen_size == 0 {
        return None;
    }
    // Use the centre of the source pixel represented by the model pixel.
    // This also makes the last model row/column reach the last monitor row/
    // column instead of stopping one source pixel short.
    let scaled = ((value as i128 * 2 + 1) * screen_size as i128) / (model_size as i128 * 2);
    let result = origin as i128 + scaled;
    i32::try_from(result).ok()
}

#[cfg(test)]
mod tests {
    use super::scale_coordinate;

    #[test]
    fn scales_resized_frame_to_monitor() {
        assert_eq!(scale_coordinate(640, 0, 1280, 1920), Some(960));
        assert_eq!(scale_coordinate(1279, 0, 1280, 1920), Some(1919));
        assert_eq!(scale_coordinate(719, 0, 720, 1080), Some(1079));
        assert_eq!(scale_coordinate(10, 0, 100, 100), Some(10));
    }

    #[test]
    fn preserves_monitor_origin() {
        assert_eq!(scale_coordinate(0, -1920, 1280, 1920), Some(-1920));
        assert_eq!(scale_coordinate(100, 1920, 1280, 1920), Some(2070));
    }

    #[test]
    fn rejects_invalid_geometry() {
        assert_eq!(scale_coordinate(-1, 0, 100, 100), None);
        assert_eq!(scale_coordinate(100, 0, 100, 100), None);
        assert_eq!(scale_coordinate(10, 0, 0, 1920), None);
        assert_eq!(scale_coordinate(10, 0, 1280, 0), None);
        assert_eq!(scale_coordinate(i64::MAX, i32::MAX, 1, 1), None);
    }
}
