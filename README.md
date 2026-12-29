# eikopixel-dib

The **Windows DIB (Device-Independent Bitmap) model** for the
[Eikopixel raster super-model](https://github.com/eikopixel/eikopixel): the
header zoo from BITMAPCOREHEADER through BITMAPV5HEADER, palette, and pixel
bits, plus a pixel decode that mirrors the Ruby ground truth (emfsvg's
`DibDecoder`) exactly, and a serializer that round-trips well-formed streams.

This crate is format-scoped: it contains no EMF or PNG concepts. The
RLE8/RLE4 decoders and the explicit bit-fields decoder are model capabilities
beyond the Ruby decoder's coverage (which returns nothing for RLE and routes
BI_BITFIELDS through its plain BI_RGB row decoders); they are exposed for the
model's completeness and tested independently. The `eikopixel` projection
(`ToSurface` / `FromSurface`) is implemented in the `eikopixel` module.

## Usage

```toml
[dependencies]
eikopixel-dib = "0.1"
```

## Tests

The capture parity suite replays the captured Ruby ground-truth corpus under
`fixtures/capture/` (`dib.bin` plus `meta.json`): every captured DIB payload
decodes to the Ruby decoder's RGBA surface pixel for pixel, and the structural
model round-trips.

The integration test in `tests/testsuite.rs` replays the shared
[eikopixel-dib-testsuite](https://github.com/eikopixel/eikopixel-dib-testsuite)
corpus and its `expectations/manifest.json` when a checkout sits next to this
repository (or is named by `$EIKOPIXEL_DIB_TESTSUITE`): every valid fixture
parses to the manifest's header, palette, mask and pixel facts and round-trips
byte-stably, and every invalid fixture is refused by `DibImage::parse`. CI
checks the testsuite out alongside this repository.

```sh
cargo test
```

## Links

* crates.io: <https://crates.io/crates/eikopixel-dib>
* the raster super-model: <https://github.com/eikopixel/eikopixel>
* PNG format model: <https://github.com/eikopixel/eikopixel-png>
* License: BSD-2-Clause
