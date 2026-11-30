//! Host pictures a sensor sees: PNG or binary PPM (P6) files, read into RGB
//! rows.

/// Largest side of a sensor picture. The picture travels inside the session's
/// device definition, and so inside every snapshot, twice; this bound keeps
/// both small.
pub const MAX_SIDE: u32 = 2048;

/// Read a PNG or binary PPM picture as width, height and RGB rows.
pub fn read(path: &std::path::Path) -> Result<(u32, u32, Vec<u8>), String> {
    let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    decode(&bytes).map_err(|error| format!("{}: {error}", path.display()))
}

/// Decode a PNG or binary PPM picture, told apart by its signature.
pub fn decode(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let (width, height, rgb) = if bytes.starts_with(b"\x89PNG") {
        png_rgb(bytes)?
    } else if bytes.starts_with(b"P6") {
        ppm_rgb(bytes)?
    } else {
        return Err("a sensor picture must be a PNG or a binary PPM (P6)".into());
    };
    if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
        return Err(format!(
            "a sensor picture is {width}x{height}; each side must be 1..={MAX_SIDE} pixels"
        ));
    }
    Ok((width, height, rgb))
}

fn png_rgb(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|error| error.to_string())?;
    let (width, height) = (reader.info().width, reader.info().height);
    if width > MAX_SIDE || height > MAX_SIDE {
        return Err(format!(
            "a sensor picture is {width}x{height}; each side must be 1..={MAX_SIDE} pixels"
        ));
    }
    let size = reader.output_buffer_size().ok_or("PNG extent overflow")?;
    let mut buffer = vec![0; size];
    let info = reader
        .next_frame(&mut buffer)
        .map_err(|error| error.to_string())?;
    let pixels = &buffer[..info.buffer_size()];
    let rgb = match info.color_type {
        png::ColorType::Rgb => pixels.to_vec(),
        png::ColorType::Rgba => pixels
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect(),
        png::ColorType::Grayscale => pixels.iter().flat_map(|value| [*value; 3]).collect(),
        png::ColorType::GrayscaleAlpha => pixels
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|pixel| [pixel[0]; 3])
            .collect(),
        other => return Err(format!("unsupported PNG color type {other:?}")),
    };
    Ok((info.width, info.height, rgb))
}

fn ppm_rgb(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut at = 0;
    let mut field = || -> Result<&str, String> {
        loop {
            match bytes.get(at) {
                Some(b'#') => {
                    while bytes.get(at).is_some_and(|byte| *byte != b'\n') {
                        at += 1;
                    }
                }
                Some(byte) if byte.is_ascii_whitespace() => at += 1,
                Some(_) => break,
                None => return Err("PPM header ends early".into()),
            }
        }
        let begin = at;
        while bytes
            .get(at)
            .is_some_and(|byte| !byte.is_ascii_whitespace())
        {
            at += 1;
        }
        std::str::from_utf8(&bytes[begin..at]).map_err(|_| "PPM header is not ASCII".into())
    };
    if field()? != "P6" {
        return Err("a PPM sensor picture must be binary (P6)".into());
    }
    let mut number = |name: &str| -> Result<u32, String> {
        field()?
            .parse::<u32>()
            .map_err(|_| format!("PPM {name} is not a number"))
    };
    let (width, height, maximum) = (number("width")?, number("height")?, number("maximum")?);
    if maximum != 255 {
        return Err("a PPM sensor picture needs 8-bit samples (maximum 255)".into());
    }
    if width > MAX_SIDE || height > MAX_SIDE {
        return Err(format!(
            "a sensor picture is {width}x{height}; each side must be 1..={MAX_SIDE} pixels"
        ));
    }
    // One whitespace byte ends the header.
    let data = bytes.get(at + 1..).unwrap_or_default();
    let size = width as usize * height as usize * 3;
    if data.len() != size {
        return Err(format!(
            "PPM holds {} sample bytes; {width}x{height} needs {size}",
            data.len()
        ));
    }
    Ok((width, height, data.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn a_binary_ppm_reads_as_its_rows() {
        let picture = decode(b"P6\n# scene\n2 1\n255\n\x01\x02\x03\x04\x05\x06").unwrap();
        assert_eq!(picture, (2, 1, vec![1, 2, 3, 4, 5, 6]));
        assert!(decode(b"P6\n2 1\n255\n\x01\x02\x03").is_err());
        assert!(decode(b"P3\n1 1\n255\n1 2 3").is_err());
        assert!(decode(b"P6\n1 1\n65535\n\x00\x00\x00\x00\x00\x00").is_err());
        assert!(decode(b"P6\n4096 1\n255\n").is_err());
    }

    #[test]
    fn a_png_reads_as_rgb_rows_whatever_its_channels() {
        let encode = |color: png::ColorType, pixels: &[u8]| {
            let mut bytes = Vec::new();
            let mut encoder = png::Encoder::new(&mut bytes, 2, 1);
            encoder.set_color(color);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(pixels)
                .unwrap();
            bytes
        };
        let rgb = encode(png::ColorType::Rgb, &[1, 2, 3, 4, 5, 6]);
        assert_eq!(decode(&rgb).unwrap(), (2, 1, vec![1, 2, 3, 4, 5, 6]));
        let rgba = encode(png::ColorType::Rgba, &[1, 2, 3, 9, 4, 5, 6, 9]);
        assert_eq!(decode(&rgba).unwrap(), (2, 1, vec![1, 2, 3, 4, 5, 6]));
        let gray = encode(png::ColorType::Grayscale, &[7, 8]);
        assert_eq!(decode(&gray).unwrap(), (2, 1, vec![7, 7, 7, 8, 8, 8]));
    }

    #[test]
    fn other_files_are_refused() {
        assert!(decode(b"GIF89a").is_err());
    }
}
