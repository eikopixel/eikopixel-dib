//! Structural serialization: `DibImage` round-trips (decode → serialize is
//! byte-stable for well-formed streams), and the RGBA → BI_RGB 32-bpp
//! bottom-up BGRA encoder mirroring emfsvg's `DibEncoder` (the PNG→DIB
//! direction of the transformer).
use crate::{
    BitmapCoreHeader, BitmapInfoHeader, DibHeader, DibImage, ExtendedHeader, PaletteEntry,
    BI_BITFIELDS, BI_PNG, BI_RGB, BI_RLE4, BI_RLE8, INFO_HEADER_SIZE,
};

impl DibImage {
    /// Structural decode: header zoo, palette, trailing pixel bits.
    ///
    /// The header fields are validated against the Windows GDI rules the
    /// shared eikopixel-dib-testsuite manifest records: positive width,
    /// non-zero height, one plane, a bit depth the header family allows, a
    /// known compression, the RLE bit-depth pairing, and the palette, mask
    /// block and pixel array inside the stream.
    pub fn parse(bytes: &[u8]) -> Result<Self, crate::Error> {
        let header = DibHeader::parse(bytes)?;
        let header_len = header.header_len();
        // Structural strictness, as the Ruby ground truth's
        // `:bmi_smaller_than_header`: a header the stream does not carry would
        // be parsed from fabricated zero reads, and its modeled fields would
        // then depend on the stream length rather than on the declared size.
        if bytes.len() < header_len {
            return Err(crate::Error::Format("header out of bounds"));
        }
        let info = header.info_fields();
        let is_core = matches!(header, DibHeader::Core(_));
        if info.width <= 0 || info.height == 0 {
            return Err(crate::Error::Format("invalid dimensions"));
        }
        if info.planes != 1 {
            return Err(crate::Error::Format("planes must be 1"));
        }
        let bit_count_allowed = if is_core {
            matches!(info.bit_count, 1 | 4 | 8 | 24)
        } else {
            matches!(info.bit_count, 1 | 4 | 8 | 16 | 24 | 32)
        };
        if !bit_count_allowed {
            return Err(crate::Error::Format("bit count invalid for the header"));
        }
        if info.compression > BI_PNG {
            return Err(crate::Error::Format("unknown compression"));
        }
        match info.compression {
            BI_RLE8 if info.bit_count != 8 => {
                return Err(crate::Error::Format("BI_RLE8 requires 8 bits per pixel"));
            }
            BI_RLE4 if info.bit_count != 4 => {
                return Err(crate::Error::Format("BI_RLE4 requires 4 bits per pixel"));
            }
            _ => {}
        }
        let palette: Vec<PaletteEntry> = match &header {
            DibHeader::Core(core) => {
                let entries = match core.bit_count {
                    1 | 4 | 8 => 1usize << core.bit_count,
                    _ => 0,
                };
                match header_len.checked_add(entries * 3) {
                    Some(end) if end <= bytes.len() => {}
                    _ => return Err(crate::Error::Format("palette out of bounds")),
                }
                (0..entries)
                    .map(|i| {
                        let at = header_len + i * 3;
                        let get = |k: usize| bytes.get(at + k).copied().unwrap_or(0);
                        PaletteEntry {
                            blue: get(0),
                            green: get(1),
                            red: get(2),
                            alpha: 0,
                        }
                    })
                    .collect()
            }
            _ => {
                let entries = match info.bit_count {
                    1 | 4 | 8 => {
                        if info.clr_used > 0 {
                            info.clr_used as usize
                        } else {
                            1 << info.bit_count
                        }
                    }
                    _ => 0,
                };
                // Structural strictness: a palette must lie inside the
                // stream; short reads would fabricate entries.
                match header_len.checked_add(entries * 4) {
                    Some(end) if end <= bytes.len() => {}
                    _ => return Err(crate::Error::Format("palette out of bounds")),
                }
                (0..entries)
                    .map(|i| PaletteEntry::parse_wire(bytes, header_len + i * 4))
                    .collect()
            }
        };
        let palette_wire = if is_core { 3 } else { 4 };
        let bits_start = header_len.saturating_add(palette.len() * palette_wire);
        // A 40-octet BITMAPINFOHEADER with BI_BITFIELDS carries its channel
        // masks in a 12-octet block between the header (and palette) and the
        // pixel bits; the extended headers carry them inside the header.
        let inline_masks = matches!(header, DibHeader::Info(_)) && info.compression == BI_BITFIELDS;
        let mask_bytes = if inline_masks { 12 } else { 0 };
        let pixels_start = bits_start
            .checked_add(mask_bytes)
            .filter(|end| *end <= bytes.len())
            .ok_or(crate::Error::Format("masks out of bounds"))?;
        match info.compression {
            BI_RGB | BI_BITFIELDS => {
                let width = u64::try_from(info.width).expect("width is validated positive");
                let height = info.height.unsigned_abs();
                let row_stride = (width * u64::from(info.bit_count)).div_ceil(32) * 4;
                let needed = row_stride
                    .checked_mul(u64::from(height))
                    .and_then(|n| n.checked_add(pixels_start as u64));
                match needed {
                    Some(end) if end <= bytes.len() as u64 => {}
                    _ => return Err(crate::Error::Format("pixel array out of bounds")),
                }
            }
            BI_RLE8 | BI_RLE4 => {
                let bpp = if info.compression == BI_RLE8 { 8 } else { 4 };
                if !crate::rle::stream_terminates(&bytes[pixels_start..], bpp) {
                    return Err(crate::Error::Format("RLE stream is truncated"));
                }
            }
            _ => {}
        }
        let pixel_bits = if bytes.len() > bits_start {
            bytes[bits_start..].to_vec()
        } else {
            Vec::new()
        };
        Ok(Self {
            header,
            palette,
            pixel_bits,
        })
    }
}

/// Emit the structural model back to bytes (recomputed palette order; a
/// strictly-parsed image round-trips byte-stably).
pub fn serialize_image(image: &DibImage) -> Vec<u8> {
    let mut out = match &image.header {
        DibHeader::Core(core) => core_header_bytes(core),
        DibHeader::Info(info) => info.serialize().to_vec(),
        DibHeader::Extended(extended) => extended_header_bytes(extended),
    };
    // The declared header size is where a reparse starts the palette and the
    // pixel bits, so the header is emitted at exactly that length: an
    // unmodeled tail travels with the model, and a hand-built header whose
    // fields overrun its declared size is clipped to it.
    out.resize(image.header.header_len(), 0);
    let palette_wire = if matches!(image.header, DibHeader::Core(_)) {
        3
    } else {
        4
    };
    for entry in &image.palette {
        if palette_wire == 3 {
            out.extend_from_slice(&[entry.blue, entry.green, entry.red]);
        } else {
            out.extend_from_slice(&entry.serialize_wire());
        }
    }
    out.extend_from_slice(&image.pixel_bits);
    out
}

fn core_header_bytes(core: &BitmapCoreHeader) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&core.header_size.to_le_bytes());
    out.extend_from_slice(&core.width.to_le_bytes());
    out.extend_from_slice(&core.height.to_le_bytes());
    out.extend_from_slice(&core.planes.to_le_bytes());
    out.extend_from_slice(&core.bit_count.to_le_bytes());
    out
}

/// The modeled fields of an extended header in wire order. Its length is the
/// boundary past which `DibImage::parse` keeps the unmodeled tail, so the two
/// never disagree about where the modeled header ends.
pub(crate) fn modeled_header_bytes(extended: &ExtendedHeader) -> Vec<u8> {
    let mut out = extended.info.serialize().to_vec();
    push_opt(&mut out, extended.red_mask);
    push_opt(&mut out, extended.green_mask);
    push_opt(&mut out, extended.blue_mask);
    push_opt(&mut out, extended.alpha_mask);
    push_opt(&mut out, extended.cs_type);
    if let Some(endpoints) = &extended.endpoints {
        for channel in [&endpoints.red, &endpoints.green, &endpoints.blue] {
            for value in channel {
                out.extend_from_slice(&value.to_le_bytes());
            }
        }
    }
    if let Some([red, green, blue]) = extended.gamma {
        out.extend_from_slice(&red.to_le_bytes());
        out.extend_from_slice(&green.to_le_bytes());
        out.extend_from_slice(&blue.to_le_bytes());
    }
    push_opt(&mut out, extended.intent.map(|v| v as u32));
    push_opt(&mut out, extended.profile_data);
    push_opt(&mut out, extended.profile_size);
    push_opt(&mut out, extended.reserved);
    out
}

fn extended_header_bytes(extended: &ExtendedHeader) -> Vec<u8> {
    let mut out = modeled_header_bytes(extended);
    out.extend_from_slice(&extended.unmodeled_tail);
    out
}

fn push_opt(out: &mut Vec<u8>, value: Option<u32>) {
    if let Some(value) = value {
        out.extend_from_slice(&value.to_le_bytes());
    }
}

/// Encode RGBA pixels as a DIB (BI_RGB, 32-bpp, bottom-up BGRA), byte-exact
/// with emfsvg's `DibEncoder`: BITMAPINFOHEADER then the pixel array, rows
/// reversed, red/blue swapped per pixel.
pub fn encode_rgba_as_bgra_rgb32(width: i32, height: i32, rgba: &[u8]) -> Vec<u8> {
    if width <= 0 || height <= 0 {
        return Vec::new();
    }
    let w = width as usize;
    let h = height as usize;
    let pixel_bytes = w.checked_mul(h).and_then(|n| n.checked_mul(4));
    let Some(pixel_bytes) = pixel_bytes else {
        return Vec::new();
    };
    if rgba.len() < pixel_bytes {
        return Vec::new();
    }
    let header = BitmapInfoHeader {
        header_size: INFO_HEADER_SIZE,
        width,
        height,
        planes: 1,
        bit_count: 32,
        compression: BI_RGB,
        image_size: u32::try_from(pixel_bytes).unwrap_or(u32::MAX),
        x_ppm: 2835,
        y_ppm: 2835,
        clr_used: 0,
        clr_important: 0,
    };
    let mut out = header.serialize().to_vec();
    let row_size = w * 4;
    for src_row in (0..h).rev() {
        let start = src_row * row_size;
        let row = &rgba[start..start + row_size];
        for pixel in row.chunks_exact(4) {
            out.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use crate::{decode, encode_rgba_as_bgra_rgb32, serialize_image, Decoded, DibHeader, DibImage};

    #[test]
    fn dib_encoder_shape_matches_ruby_layout() {
        // 2x2 RGBA: rows bottom-up, BGRA on the wire.
        let rgba = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let dib = encode_rgba_as_bgra_rgb32(2, 2, &rgba);
        assert_eq!(dib.len(), 40 + 16);
        assert_eq!(&dib[..4], &40u32.to_le_bytes());
        // First wire row is source row 1 (bottom-up): BGRA of 9,10,11,12.
        assert_eq!(&dib[40..44], &[11, 10, 9, 12]);
        // Decoding it back yields the original RGBA (alpha forced opaque if
        // all zero; here alpha is nonzero).
        match decode(&dib, None, None).expect("decode") {
            Decoded::Rgba(surface) => assert_eq!(surface.rgba, rgba),
            other => panic!("expected rgba, got {other:?}"),
        }
    }

    #[test]
    fn structural_round_trip_is_byte_stable() {
        let rgba = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let dib = encode_rgba_as_bgra_rgb32(2, 1, &rgba);
        let image = DibImage::parse(&dib).expect("parse");
        assert!(matches!(image.header, DibHeader::Info(_)));
        assert_eq!(serialize_image(&image), dib);
    }

    /// The dib fuzz target's 2026-12-14 round-trip assertion, verbatim
    /// artifact `crash-5e567e66dd0dc06cc56f3225e9c6e48d4d5c5edc` (Native fuzz
    /// run 49132072419): a 102-byte stream declaring a 64-byte header, the
    /// one extended size whose tail (offsets 60..64) no modeled field covers.
    /// `DibImage::parse` starts the palette and the pixel bits at the declared
    /// size, so a serializer that emitted only the 60 modeled bytes moved the
    /// reparsed boundary and dropped the first four pixel bytes.
    const HEADER_TAIL_CRASHER: [u8; 102] = [
        0x40, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x04,
        0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91,
        0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91,
        0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x91, 0x00, 0x00, 0x00, 0x00, 0x00, 0x20, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0x51, 0x00,
        0x00, 0x51, 0x51, 0x4d, 0x4d, 0x4d, 0x00, 0x78, 0x78, 0x78, 0x00, 0x64, 0x64, 0x64, 0x00,
        0x13, 0x30, 0x03, 0x02, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f,
    ];

    /// The crash artifact is field-invalid (bit depth 37124, an unknown
    /// compression), so the strict parse refuses it before any round trip.
    #[test]
    fn the_header_tail_crasher_is_refused() {
        assert!(DibImage::parse(&HEADER_TAIL_CRASHER).is_err());
    }

    /// The same 64-byte-header stream with its header fields repaired to a
    /// well-formed 3x1 24-bpp BI_RGB image: offsets 60..64 carry no modeled
    /// field, so serialization must emit the declared header length and keep
    /// the tail verbatim.
    fn header_tail_fixture() -> [u8; 102] {
        let mut dib = HEADER_TAIL_CRASHER;
        dib[14..16].copy_from_slice(&24u16.to_le_bytes()); // 24-bpp: no palette
        dib[16..20].copy_from_slice(&0u32.to_le_bytes()); // BI_RGB
        dib
    }

    #[test]
    fn structural_round_trip_emits_the_declared_header_length() {
        let dib = header_tail_fixture();
        let image = DibImage::parse(&dib).expect("parses");
        assert!(matches!(image.header, DibHeader::Extended(_)));
        let bytes = serialize_image(&image);
        assert_eq!(bytes.len(), dib.len());
        assert_eq!(&bytes[..4], &64u32.to_le_bytes());
        assert_eq!(bytes, dib);
        assert_eq!(DibImage::parse(&bytes).expect("reparses"), image);
    }

    /// The unmodeled header tail is carried verbatim: byte stability is not an
    /// accident of a zero-filled tail.
    #[test]
    fn structural_round_trip_keeps_an_unmodeled_header_tail() {
        let mut dib = header_tail_fixture();
        dib[60..64].copy_from_slice(&[0xab, 0xcd, 0xef, 0x12]);
        let image = DibImage::parse(&dib).expect("parses");
        assert_eq!(serialize_image(&image), dib);
        assert_eq!(DibImage::parse(&dib).expect("reparses"), image);
    }

    /// Every extended size the model accepts emits its own declared length:
    /// 52, 56, 64, 108 and 124 all carry the palette after that offset.
    #[test]
    fn every_extended_size_serializes_to_its_declared_length() {
        for declared in [52u32, 56, 64, 108, 124] {
            let mut dib: Vec<u8> = (0..declared as usize + 8)
                .map(|i| u8::try_from(i % 251).unwrap_or(0))
                .collect();
            dib[0..4].copy_from_slice(&declared.to_le_bytes());
            dib[4..8].copy_from_slice(&1i32.to_le_bytes()); // width 1
            dib[8..12].copy_from_slice(&1i32.to_le_bytes()); // height 1
            dib[12..14].copy_from_slice(&1u16.to_le_bytes()); // planes 1
            dib[14..16].copy_from_slice(&24u16.to_le_bytes()); // 24-bpp: no palette
            dib[16..20].copy_from_slice(&0u32.to_le_bytes()); // BI_RGB
            let image = DibImage::parse(&dib).expect("a full-length extended header parses");
            let bytes = serialize_image(&image);
            assert_eq!(bytes.len(), dib.len(), "biSize {declared}");
            assert_eq!(&bytes[..4], &declared.to_le_bytes());
            assert_eq!(
                DibImage::parse(&bytes).expect("reparses"),
                image,
                "biSize {declared}"
            );
        }
    }

    /// A stream that does not carry its declared header is rejected, as the
    /// Ruby ground truth's `:bmi_smaller_than_header` rejects it: parsing it
    /// from fabricated zero reads yields a header whose length the serializer
    /// cannot reproduce.
    #[test]
    fn a_header_past_the_stream_is_rejected() {
        for declared in [40u32, 52, 56, 64, 108, 124] {
            let mut dib = vec![0u8; declared as usize - 1];
            dib[0..4].copy_from_slice(&declared.to_le_bytes());
            dib[14..16].copy_from_slice(&24u16.to_le_bytes());
            let Err(error) = DibImage::parse(&dib) else {
                panic!("biSize {declared}: a truncated header must not parse");
            };
            assert!(
                matches!(error, crate::Error::Format("header out of bounds")),
                "biSize {declared}: {error}"
            );
        }
    }
}
