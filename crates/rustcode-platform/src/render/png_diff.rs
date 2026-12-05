//! Unconditional 8-bit RGBA PNG codec and tolerant pixel differ for golden image verification.

use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::Path;

/// Default maximum per-channel delta (0..=255) that still counts as the same pixel.
pub const DEFAULT_GOLDEN_CHANNEL_TOLERANCE: u8 = 24;

/// Result of comparing (or updating/recording) a rendered frame against a golden baseline.
#[derive(Debug, Clone, PartialEq)]
pub enum GoldenOutcome {
    /// `update_golden` was enabled and the baseline PNG at `golden_path` was written.
    Updated,
    /// No baseline existed and `require_golden` was false; the candidate PNG was saved to
    /// `actual_out_path`.
    Recorded,
    /// The actual frame matched the baseline within `max_diff_fraction`.
    Matched { diff_fraction: f64 },
}

fn expected_rgba_len(width: u32, height: u32) -> Result<usize, String> {
    if width == 0 || height == 0 {
        return Err(format!(
            "PNG dimensions must be non-zero (got {width}x{height})"
        ));
    }
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| format!("PNG dimensions overflow buffer size ({width}x{height})"))
}

/// Decode an 8-bit RGBA PNG file into `(width, height, rgba_bytes)`.
pub fn read_png_rgba(path: &Path) -> Result<(u32, u32, Vec<u8>), String> {
    let file =
        File::open(path).map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
    let mut reader = png::Decoder::new(BufReader::new(file))
        .read_info()
        .map_err(|e| format!("PNG header ({}): {e}", path.display()))?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| format!("PNG is too large ({})", path.display()))?;
    let mut data = vec![0; size];
    let info = reader
        .next_frame(&mut data)
        .map_err(|e| format!("PNG data ({}): {e}", path.display()))?;
    if info.color_type != png::ColorType::Rgba || info.bit_depth != png::BitDepth::Eight {
        return Err(format!(
            "Expected an 8-bit RGBA PNG ({}, got {:?}/{:?})",
            path.display(),
            info.color_type,
            info.bit_depth
        ));
    }
    data.truncate(info.buffer_size());
    Ok((info.width, info.height, data))
}

/// Encode raw 8-bit RGBA pixels as a PNG at `path`, creating parent directories if needed.
pub fn write_png_rgba(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    let expected = expected_rgba_len(width, height)?;
    if rgba.len() != expected {
        return Err(format!(
            "RGBA byte length mismatch for {width}x{height}: got {}, expected {expected}",
            rgba.len()
        ));
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
    }
    let file =
        File::create(path).map_err(|e| format!("Cannot create {}: {e}", path.display()))?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|e| format!("PNG header ({}): {e}", path.display()))?;
    writer
        .write_image_data(rgba)
        .map_err(|e| format!("PNG data ({}): {e}", path.display()))?;
    writer
        .finish()
        .map_err(|e| format!("PNG finish ({}): {e}", path.display()))
}

/// Compute the fraction of pixels in `0.0..=1.0` where any RGBA channel differs by strictly more
/// than `channel_tolerance`.
pub fn diff_rgba(
    actual: &[u8],
    expected: &[u8],
    width: u32,
    height: u32,
    channel_tolerance: u8,
) -> Result<f64, String> {
    let expected_len = expected_rgba_len(width, height)?;
    if actual.len() != expected_len {
        return Err(format!(
            "Actual RGBA byte length mismatch for {width}x{height}: got {}, expected {expected_len}",
            actual.len()
        ));
    }
    if expected.len() != expected_len {
        return Err(format!(
            "Expected RGBA byte length mismatch for {width}x{height}: got {}, expected {expected_len}",
            expected.len()
        ));
    }

    let mut differing: usize = 0;
    for (a, e) in actual
        .as_chunks::<4>()
        .0
        .iter()
        .zip(expected.as_chunks::<4>().0.iter())
    {
        if a[0].abs_diff(e[0]) > channel_tolerance
            || a[1].abs_diff(e[1]) > channel_tolerance
            || a[2].abs_diff(e[2]) > channel_tolerance
            || a[3].abs_diff(e[3]) > channel_tolerance
        {
            differing += 1;
        }
    }
    let total_pixels = f64::from(width) * f64::from(height);
    Ok(differing as f64 / total_pixels)
}

/// Compare an RGBA frame against a golden baseline PNG, or update/record it according to mode flags.
///
/// - When `update_golden` is `true`, writes `actual_rgba` to `golden_path` and returns
///   [`GoldenOutcome::Updated`].
/// - When `golden_path` does not exist:
///   - If `require_golden` is `false`, writes `actual_rgba` to `actual_out_path` and returns
///     [`GoldenOutcome::Recorded`].
///   - If `require_golden` is `true`, saves a best-effort candidate to `actual_out_path` and
///     returns `Err(...)`.
/// - When `golden_path` exists, decodes it and compares via [`diff_rgba`]. On dimension mismatch
///   or when `diff_fraction > max_diff_fraction`, writes `actual_rgba` to `actual_out_path` and
///   returns `Err(...)`.
#[allow(clippy::too_many_arguments)]
pub fn compare_or_update_golden(
    golden_path: &Path,
    actual_out_path: &Path,
    width: u32,
    height: u32,
    actual_rgba: &[u8],
    channel_tolerance: u8,
    max_diff_fraction: f64,
    update_golden: bool,
    require_golden: bool,
) -> Result<GoldenOutcome, String> {
    let expected_len = expected_rgba_len(width, height)?;
    if actual_rgba.len() != expected_len {
        return Err(format!(
            "Actual RGBA byte length mismatch for {width}x{height}: got {}, expected {expected_len}",
            actual_rgba.len()
        ));
    }
    if !max_diff_fraction.is_finite() || !(0.0..=1.0).contains(&max_diff_fraction) {
        return Err(format!(
            "Invalid max_diff_fraction {max_diff_fraction} (expected finite value in 0.0..=1.0)"
        ));
    }

    if update_golden {
        write_png_rgba(golden_path, width, height, actual_rgba)?;
        return Ok(GoldenOutcome::Updated);
    }

    if !golden_path.is_file() {
        if require_golden {
            let _ = write_png_rgba(actual_out_path, width, height, actual_rgba);
            return Err(format!(
                "Missing required golden baseline {} (saved actual candidate to {})",
                golden_path.display(),
                actual_out_path.display()
            ));
        }
        write_png_rgba(actual_out_path, width, height, actual_rgba)?;
        return Ok(GoldenOutcome::Recorded);
    }

    let (expected_w, expected_h, expected_rgba) = read_png_rgba(golden_path)?;
    if (width, height) != (expected_w, expected_h) {
        write_png_rgba(actual_out_path, width, height, actual_rgba)?;
        return Err(format!(
            "Golden {} dimension mismatch: actual {width}x{height} vs expected {expected_w}x{expected_h} (saved actual to {})",
            golden_path.display(),
            actual_out_path.display()
        ));
    }

    let diff_fraction = diff_rgba(actual_rgba, &expected_rgba, width, height, channel_tolerance)?;
    if diff_fraction > max_diff_fraction {
        write_png_rgba(actual_out_path, width, height, actual_rgba)?;
        return Err(format!(
            "Golden {} mismatch: {:.3}% of pixels differ (allowed {:.3}%, channel tolerance {channel_tolerance}; saved actual to {})",
            golden_path.display(),
            diff_fraction * 100.0,
            max_diff_fraction * 100.0,
            actual_out_path.display()
        ));
    }

    Ok(GoldenOutcome::Matched { diff_fraction })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_2x2() -> Vec<u8> {
        vec![
            10, 20, 30, 255, // (0, 0)
            200, 100, 50, 255, // (1, 0)
            0, 0, 0, 255, // (0, 1)
            255, 255, 255, 255, // (1, 1)
        ]
    }

    #[test]
    fn test_diff_rgba_identical_is_zero() {
        let pixels = sample_2x2();
        let diff = diff_rgba(&pixels, &pixels, 2, 2, DEFAULT_GOLDEN_CHANNEL_TOLERANCE).unwrap();
        assert_eq!(diff, 0.0);
        let zero_tol = diff_rgba(&pixels, &pixels, 2, 2, 0).unwrap();
        assert_eq!(zero_tol, 0.0);
    }

    #[test]
    fn test_diff_rgba_within_tolerance_is_zero() {
        let expected = sample_2x2();
        let mut actual = expected.clone();
        // Shift each channel by exactly DEFAULT_GOLDEN_CHANNEL_TOLERANCE (24)
        actual[0] = expected[0] + DEFAULT_GOLDEN_CHANNEL_TOLERANCE;
        actual[5] = expected[5] - DEFAULT_GOLDEN_CHANNEL_TOLERANCE;
        actual[10] = expected[10] + DEFAULT_GOLDEN_CHANNEL_TOLERANCE;
        actual[15] = expected[15] - DEFAULT_GOLDEN_CHANNEL_TOLERANCE;

        let diff = diff_rgba(&actual, &expected, 2, 2, DEFAULT_GOLDEN_CHANNEL_TOLERANCE).unwrap();
        assert_eq!(diff, 0.0);
    }

    #[test]
    fn test_diff_rgba_over_tolerance_exact_fraction() {
        let expected = sample_2x2();

        // 1 of 4 pixels exceeds tolerance by 1 -> 0.25
        let mut one_changed = expected.clone();
        one_changed[0] = expected[0] + DEFAULT_GOLDEN_CHANNEL_TOLERANCE + 1;
        assert_eq!(
            diff_rgba(&one_changed, &expected, 2, 2, DEFAULT_GOLDEN_CHANNEL_TOLERANCE).unwrap(),
            0.25
        );

        // 2 of 4 pixels exceed tolerance (including alpha channel) -> 0.50
        let mut two_changed = one_changed;
        two_changed[15] = expected[15] - DEFAULT_GOLDEN_CHANNEL_TOLERANCE - 1;
        assert_eq!(
            diff_rgba(&two_changed, &expected, 2, 2, DEFAULT_GOLDEN_CHANNEL_TOLERANCE).unwrap(),
            0.5
        );
    }

    #[test]
    fn test_diff_rgba_dimension_and_length_mismatch_error() {
        let pixels = sample_2x2();
        assert!(diff_rgba(&pixels[..8], &pixels, 2, 2, DEFAULT_GOLDEN_CHANNEL_TOLERANCE).is_err());
        assert!(diff_rgba(&pixels, &pixels[..8], 2, 2, DEFAULT_GOLDEN_CHANNEL_TOLERANCE).is_err());
        assert!(diff_rgba(&pixels, &pixels, 1, 2, DEFAULT_GOLDEN_CHANNEL_TOLERANCE).is_err());
        assert!(diff_rgba(&[], &[], 0, 2, DEFAULT_GOLDEN_CHANNEL_TOLERANCE).is_err());
        assert!(diff_rgba(&[], &[], 2, 0, DEFAULT_GOLDEN_CHANNEL_TOLERANCE).is_err());
    }

    #[test]
    fn test_png_write_and_read_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("sample.png");
        let pixels = sample_2x2();

        write_png_rgba(&path, 2, 2, &pixels).unwrap();
        let (w, h, decoded) = read_png_rgba(&path).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(decoded, pixels);

        // Invalid byte length fails cleanly
        assert!(write_png_rgba(&dir.path().join("bad.png"), 2, 2, &pixels[..8]).is_err());
        // Missing file fails cleanly
        assert!(read_png_rgba(&dir.path().join("missing.png")).is_err());
        // Corrupt PNG fails cleanly
        let corrupt = dir.path().join("corrupt.png");
        std::fs::write(&corrupt, b"not a png").unwrap();
        assert!(read_png_rgba(&corrupt).is_err());
    }

    #[test]
    fn test_compare_or_update_golden_modes() {
        let dir = tempfile::tempdir().unwrap();
        let golden = dir.path().join("goldens").join("windows").join("editor.png");
        let actual_out = dir.path().join("output").join("editor.png");
        let pixels = sample_2x2();

        // Missing golden with require_golden=false records actual candidate.
        let recorded = compare_or_update_golden(
            &golden,
            &actual_out,
            2,
            2,
            &pixels,
            DEFAULT_GOLDEN_CHANNEL_TOLERANCE,
            0.01,
            false,
            false,
        )
        .unwrap();
        assert_eq!(recorded, GoldenOutcome::Recorded);
        assert!(!golden.exists());
        assert!(actual_out.is_file());
        let (rw, rh, rec_pixels) = read_png_rgba(&actual_out).unwrap();
        assert_eq!((rw, rh, rec_pixels), (2, 2, pixels.clone()));

        // Missing golden with require_golden=true fails.
        let missing_err = compare_or_update_golden(
            &golden,
            &actual_out,
            2,
            2,
            &pixels,
            DEFAULT_GOLDEN_CHANNEL_TOLERANCE,
            0.01,
            false,
            true,
        )
        .unwrap_err();
        assert!(missing_err.contains("Missing required golden"));

        // Update mode writes the golden baseline.
        let updated = compare_or_update_golden(
            &golden,
            &actual_out,
            2,
            2,
            &pixels,
            DEFAULT_GOLDEN_CHANNEL_TOLERANCE,
            0.01,
            true,
            true,
        )
        .unwrap();
        assert_eq!(updated, GoldenOutcome::Updated);
        assert!(golden.is_file());

        // Matching image succeeds with diff_fraction == 0.0.
        std::fs::remove_file(&actual_out).unwrap();
        let matched = compare_or_update_golden(
            &golden,
            &actual_out,
            2,
            2,
            &pixels,
            DEFAULT_GOLDEN_CHANNEL_TOLERANCE,
            0.01,
            false,
            true,
        )
        .unwrap();
        assert_eq!(matched, GoldenOutcome::Matched { diff_fraction: 0.0 });
        assert!(!actual_out.exists());

        // Mismatching image fails and writes actual candidate to actual_out.
        let mut mutated = pixels.clone();
        mutated[0] = 200; // 1 of 4 pixels = 25% > 1%
        let mismatch_err = compare_or_update_golden(
            &golden,
            &actual_out,
            2,
            2,
            &mutated,
            DEFAULT_GOLDEN_CHANNEL_TOLERANCE,
            0.01,
            false,
            true,
        )
        .unwrap_err();
        assert!(mismatch_err.contains("mismatch"));
        assert!(actual_out.is_file());
        assert_eq!(read_png_rgba(&actual_out).unwrap().2, mutated);

        // Dimension mismatch against existing golden fails and writes actual candidate.
        std::fs::remove_file(&actual_out).unwrap();
        let smaller = pixels[..8].to_vec();
        let dim_err = compare_or_update_golden(
            &golden,
            &actual_out,
            1,
            2,
            &smaller,
            DEFAULT_GOLDEN_CHANNEL_TOLERANCE,
            0.01,
            false,
            true,
        )
        .unwrap_err();
        assert!(dim_err.contains("dimension mismatch"));
        assert_eq!(read_png_rgba(&actual_out).unwrap(), (1, 2, smaller));
    }
}
