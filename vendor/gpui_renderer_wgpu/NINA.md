# Nina backport of GPUI #471

Source: `gpui_renderer_wgpu` 0.3.0 from crates.io, archive SHA-256 `4e18c61ed6fc8c58788a14d847138a601f80e35298c7a51c03e5063624ab1a60`.
The Apache 2.0 license is retained.

The only behavior change is in `src/cosmic_text_system.rs`.
It backports [GPUI #471](https://github.com/zed-industries/gpui/pull/471) to the 0.3.0 font loader: require the `m` glyph for a primary face, not for explicit fallbacks.
Other changes are whitespace and line wrapping for Nina's linter.
Remove this copy and the workspace `[patch.crates-io]` entry when Nina upgrades to a GPUI release containing that fix.
Nina's regression test lives in `crates/nina-gpui/src/cell_painter.rs` and uses a synthetic font that maps `m` and U+F002 to the same box.
