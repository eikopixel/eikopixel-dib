//! Conformance against the shared corpus when the eikopixel-dib-testsuite
//! checkout is present: every valid stream parses to the manifest's header,
//! palette, mask and pixel facts and round-trips byte-stably; every invalid
//! stream is refused.

use eikopixel_dib::{
    decode, decode_rle4, decode_rle8, serialize_image, Decoded, DibHeader, DibImage,
};
use std::fs;
use std::path::{Path, PathBuf};

fn suite_dir() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("EIKOPIXEL_DIB_TESTSUITE") {
        return Some(PathBuf::from(path));
    }
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find_map(|dir| {
            let candidate = dir.join("eikopixel-dib-testsuite");
            (candidate
                .join("expectations")
                .join("manifest.json")
                .exists())
            .then_some(candidate)
        })
}

/// The header name the manifest records for a declared header size.
fn header_name(header_size: u32) -> &'static str {
    match header_size {
        12 => "BITMAPCOREHEADER",
        40 => "BITMAPINFOHEADER",
        52 => "BITMAPV2INFOHEADER",
        56 => "BITMAPV3INFOHEADER",
        64 => "OS22XBITMAPHEADER",
        108 => "BITMAPV4HEADER",
        124 => "BITMAPV5HEADER",
        _ => "UNKNOWN",
    }
}

fn mask_value(masks: &serde_json::Value, channel: &str) -> Option<u32> {
    masks
        .get(channel)
        .and_then(|value| u32::try_from(value.as_u64().expect("mask value")).ok())
}

#[test]
fn the_shared_corpus_matches_the_manifest() {
    let Some(suite) = suite_dir() else {
        eprintln!("skipping: no eikopixel-dib-testsuite checkout next to this repo");
        return;
    };
    let manifest: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(suite.join("expectations").join("manifest.json"))
            .expect("manifest is readable"),
    )
    .expect("manifest is valid JSON");
    let corpus = suite.join("corpus");

    let mut checked = 0;
    let mut seen: Vec<String> = Vec::new();
    for fixture in fs::read_dir(corpus.join("synthetic")).expect("synthetic directory is readable")
    {
        let path = fixture.expect("fixture is readable").path();
        let relative = format!(
            "synthetic/{}",
            path.file_name().expect("fixture name").to_string_lossy()
        );
        let Some(entry) = manifest["fixtures"].get(&relative) else {
            panic!("{relative}: missing from the manifest");
        };
        let bytes = fs::read(&path).expect("fixture is readable");
        let parsed = DibImage::parse(&bytes);
        checked += 1;
        seen.push(relative.clone());

        match entry["status"].as_str().expect("manifest status") {
            "ok" => {
                let image = parsed.unwrap_or_else(|error| {
                    panic!("{relative}: the suite expects a clean parse; failed with {error}")
                });
                let info = image.header.info_fields();
                let header_size = info.header_size;

                assert_eq!(
                    u64::from(header_size),
                    entry["header_size"].as_u64().expect("manifest header_size"),
                    "{relative}: header size differs from the manifest"
                );
                assert_eq!(
                    header_name(header_size),
                    entry["header"].as_str().expect("manifest header"),
                    "{relative}: header name differs from the manifest"
                );
                assert_eq!(
                    i64::from(info.width),
                    entry["width"].as_i64().expect("manifest width"),
                    "{relative}: width differs from the manifest"
                );
                assert_eq!(
                    i64::from(info.height),
                    entry["height"].as_i64().expect("manifest height"),
                    "{relative}: height differs from the manifest"
                );
                assert_eq!(
                    u64::from(info.planes),
                    entry["planes"].as_u64().expect("manifest planes"),
                    "{relative}: planes differ from the manifest"
                );
                assert_eq!(
                    u64::from(info.bit_count),
                    entry["bit_count"].as_u64().expect("manifest bit_count"),
                    "{relative}: bit count differs from the manifest"
                );
                assert_eq!(
                    u64::from(info.compression),
                    entry["compression"].as_u64().expect("manifest compression"),
                    "{relative}: compression differs from the manifest"
                );
                assert_eq!(
                    image.palette.len() as u64,
                    entry["palette_entries"]
                        .as_u64()
                        .expect("manifest palette_entries"),
                    "{relative}: palette entry count differs from the manifest"
                );
                assert_eq!(
                    info.height < 0,
                    entry["top_down"].as_bool().expect("manifest top_down"),
                    "{relative}: top_down differs from the manifest"
                );

                // A 40-octet BITMAPINFOHEADER with BI_BITFIELDS keeps its
                // 12-octet mask block at the head of `pixel_bits`; the
                // extended headers carry their masks inside the header.
                let inline_mask = match &image.header {
                    DibHeader::Info(_) if info.compression == 3 => 12u64,
                    _ => 0,
                };
                let palette_wire = if matches!(image.header, DibHeader::Core(_)) {
                    3u64
                } else {
                    4u64
                };
                let pixel_offset = u64::from(header_size)
                    + image.palette.len() as u64 * palette_wire
                    + inline_mask;
                assert_eq!(
                    pixel_offset,
                    entry["pixel_offset"]
                        .as_u64()
                        .expect("manifest pixel_offset"),
                    "{relative}: pixel offset differs from the manifest"
                );
                assert_eq!(
                    image.pixel_bits.len() as u64,
                    entry["pixel_bytes"].as_u64().expect("manifest pixel_bytes") + inline_mask,
                    "{relative}: pixel byte count differs from the manifest"
                );
                if let Some(stride) = entry.get("row_stride").and_then(|v| v.as_u64()) {
                    let width = u64::from(info.width.unsigned_abs());
                    let expected = (width * u64::from(info.bit_count)).div_ceil(32) * 4;
                    assert_eq!(
                        expected, stride,
                        "{relative}: row stride differs from the manifest"
                    );
                }
                if let Some(masks) = entry.get("masks") {
                    match &image.header {
                        DibHeader::Extended(extended) => {
                            assert_eq!(extended.red_mask, mask_value(masks, "red"));
                            assert_eq!(extended.green_mask, mask_value(masks, "green"));
                            assert_eq!(extended.blue_mask, mask_value(masks, "blue"));
                            assert_eq!(extended.alpha_mask, mask_value(masks, "alpha"));
                        }
                        DibHeader::Info(_) => {
                            assert_eq!(inline_mask, 12, "{relative}: inline mask block");
                            let stored = |at: usize| {
                                u32::from_le_bytes(
                                    image.pixel_bits[at..at + 4]
                                        .try_into()
                                        .expect("four mask bytes"),
                                )
                            };
                            assert_eq!(Some(stored(0)), mask_value(masks, "red"));
                            assert_eq!(Some(stored(4)), mask_value(masks, "green"));
                            assert_eq!(Some(stored(8)), mask_value(masks, "blue"));
                            assert!(masks.get("alpha").is_none());
                        }
                        DibHeader::Core(_) => {
                            panic!("{relative}: a core header carries no channel masks")
                        }
                    }
                }

                assert_eq!(
                    serialize_image(&image),
                    bytes,
                    "{relative}: the structural model does not round-trip byte-stably"
                );

                // Pixel decode on the valid corpus: INFO-and-later headers go
                // through the Ruby-mirroring decoder; the core headers use the
                // struct-only path (the decoder reads the 40-octet INFO
                // window).
                let core = matches!(image.header, DibHeader::Core(_));
                match info.compression {
                    0 | 3 if !core => match decode(&bytes, None, None) {
                        Some(Decoded::Rgba(surface)) => {
                            assert_eq!(
                                i64::from(surface.width),
                                i64::from(info.width),
                                "{relative}: decoded width"
                            );
                            assert_eq!(
                                u64::from(surface.height.unsigned_abs()),
                                u64::from(info.height.unsigned_abs()),
                                "{relative}: decoded height"
                            );
                            assert_eq!(
                                surface.rgba.len() as u64,
                                u64::from(info.width.unsigned_abs())
                                    * u64::from(info.height.unsigned_abs())
                                    * 4,
                                "{relative}: decoded surface is not RGBA-8"
                            );
                        }
                        other => panic!("{relative}: expected an rgba decode, got {other:?}"),
                    },
                    1 => {
                        let bitmap = decode_rle8(&bytes, Some(pixel_offset as usize))
                            .unwrap_or_else(|| panic!("{relative}: BI_RLE8 did not decode"));
                        assert_eq!(
                            (bitmap.width, bitmap.height),
                            (
                                info.width.unsigned_abs() as usize,
                                info.height.unsigned_abs() as usize
                            ),
                            "{relative}: BI_RLE8 dimensions"
                        );
                        assert_eq!(
                            bitmap.indices.len(),
                            bitmap.width * bitmap.height,
                            "{relative}: BI_RLE8 index count"
                        );
                    }
                    2 => {
                        let bitmap = decode_rle4(&bytes, Some(pixel_offset as usize))
                            .unwrap_or_else(|| panic!("{relative}: BI_RLE4 did not decode"));
                        assert_eq!(
                            (bitmap.width, bitmap.height),
                            (
                                info.width.unsigned_abs() as usize,
                                info.height.unsigned_abs() as usize
                            ),
                            "{relative}: BI_RLE4 dimensions"
                        );
                        assert_eq!(
                            bitmap.indices.len(),
                            bitmap.width * bitmap.height,
                            "{relative}: BI_RLE4 index count"
                        );
                    }
                    _ => {}
                }
            }
            "error" => {
                let kind = entry["error"].as_str().expect("manifest error kind");
                assert!(
                    parsed.is_err(),
                    "{relative}: the suite expects {kind}; eikopixel-dib accepted it"
                );
            }
            other => panic!("{relative}: unknown status {other}"),
        }
    }

    let mut manifest_fixtures: Vec<String> = manifest["fixtures"]
        .as_object()
        .expect("manifest fixtures")
        .keys()
        .cloned()
        .collect();
    manifest_fixtures.sort();
    seen.sort();
    assert_eq!(
        seen, manifest_fixtures,
        "the corpus and the manifest disagree on the fixture set"
    );
    assert!(
        checked >= 30,
        "the corpus unexpectedly shrank: only {checked} fixtures"
    );
    eprintln!("eikopixel-dib-testsuite: checked {checked} fixtures");
}
