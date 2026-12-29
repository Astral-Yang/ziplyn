# Third-Party Licenses

Ziplyn is licensed under the [MIT License](LICENSE), retaining upstream copyright
© 2026 doaipm (Ziplark). It builds upon `ziplark-core`, CPUI, and the third-party
open-source components listed below.

## Upstream Core & UI Framework

- **Ziplark (`ziplark-core`, `ziplark-cli`, `ziplark-mcp`)** — MIT License, Copyright © 2026 [doaipm](https://doaipm.com) (<https://github.com/zhitongblog/ziplark>).
- **CPUI (`cpui`, `cpui-render`, `cpui-icons`, `cpui-desktop`, `cpui-notify`)** — Apache-2.0 License, Copyright Chenyme / DEEIX AI (<https://github.com/DEEIX-AI/cpui>). See [`NOTICE`](NOTICE).

## UnRAR (RAR / RAR5 extraction)

RAR archive **extraction** is provided by the **UnRAR** library (via the
`unrar_sys` crate, which vendors and builds the UnRAR C++ source; `ziplark-core`
drives its C API directly — see `crates/ziplark-core/src/formats/rar/raw.rs`).
UnRAR is **not** covered by the MIT license — it is distributed under the
**UnRAR license**, whose key terms are:

> The UnRAR sources may be used in any software to handle RAR archives without
> limitations free of charge, but **cannot be used to develop RAR (WinRAR)
> compatible archiver and to re-create the RAR compression algorithm, which is
> proprietary.** Distribution of modified UnRAR sources in separate form or as a
> part of other software is permitted, provided that the full text of this
> paragraph, starting from "The UnRAR sources", is included.

Ziplyn uses UnRAR **only to extract** RAR archives; it does not, and cannot, be
used to create RAR archives or re-create the RAR compression algorithm.
UnRAR © Alexander Roshal. See <https://www.rarlab.com/rar_add.htm>.

## Bundled & Resolved Rust Crates

The following third-party crates appear in Ziplyn's resolved dependency graph
(including platform-specific and dev-test dependencies):

**(Apache-2.0 OR MIT) AND BSD-3-Clause**
`encoding_rs 0.8.41`

**(MIT OR Apache-2.0) AND Unicode-3.0**
`unicode-ident 1.0.24`, `unicode-properties 0.1.5`

**0BSD OR MIT OR Apache-2.0**
`adler2 2.0.1`

**Apache-2.0**
`ab_glyph 0.2.33`, `ab_glyph_rasterizer 0.1.10`, `accesskit_winit 0.34.3`, `cpui 0.4.0`, `cpui-desktop 0.4.0`, `cpui-icons 0.4.0`, `cpui-notify 0.4.0`, `cpui-render 0.4.0`, `gethostname 1.1.0`, `lzma-rust2 0.20.1`, `lzma-rust2 0.26.1`, `owned_ttf_parser 0.25.3`, `sevenz-rust2 0.22.2`, `winit 0.30.13`

**Apache-2.0 AND MIT**
`dpi 0.1.2`

**Apache-2.0 AND OFL-1.1**
`cpui-test 0.4.0`

**Apache-2.0 OR MIT**
`async-channel 2.5.0`, `async-executor 1.14.1`, `async-io 2.6.0`, `async-lock 3.5.0`, `async-process 2.6.0`, `async-signal 0.2.15`, `async-task 4.8.0`, `atomic-waker 1.1.2`, `atspi 0.29.0`, `atspi-common 0.13.0`, `atspi-proxies 0.13.0`, `autocfg 1.5.1`, `blocking 1.7.0`, `chardetng 0.1.17`, `cmov 0.5.4`, `concurrent-queue 2.5.0`, `const-oid 0.10.2`, `ctor 0.10.1`, `ctutils 0.4.9`, `dtor 0.8.1`, `equivalent 1.0.2`, `event-listener 5.4.2`, `event-listener-strategy 0.5.4`, `fastrand 2.4.1`, `futures-lite 2.7.0`, `indexmap 2.14.0`, `multiversion_no_op 1.0.0`, `parking 2.2.1`, `pin-project 1.2.0`, `pin-project-internal 1.2.0`, `pin-project-lite 0.2.17`, `polling 3.12.0`, `simd_cesu8 1.2.1`, `utf8_iter 1.0.4`, `uuid 1.23.3`, `zeno 0.3.3`, `zeroize 1.9.0`, `zeroize_derive 1.5.0`

**Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT**
`linux-raw-sys 0.12.1`, `linux-raw-sys 0.4.15`, `rustix 0.38.44`, `rustix 1.1.4`, `wasip2 1.0.4+wasi-0.2.12`, `wasip3 0.4.0+wasi-0.3.0-rc-2026-01-06`, `wasm-encoder 0.244.0`, `wasm-metadata 0.244.0`, `wasmparser 0.244.0`, `wit-bindgen 0.51.0`, `wit-bindgen 0.57.1`, `wit-bindgen-core 0.51.0`, `wit-bindgen-rust 0.51.0`, `wit-bindgen-rust-macro 0.51.0`, `wit-component 0.244.0`, `wit-parser 0.244.0`

**BSD-2-Clause**
`arrayref 0.3.9`

**BSD-2-Clause OR Apache-2.0 OR MIT**
`zerocopy 0.8.66`, `zerocopy-derive 0.8.66`

**BSD-3-Clause**
`subtle 2.6.1`, `tiny-skia 0.11.4`, `tiny-skia-path 0.11.4`, `zstd 0.14.6`, `zstd-safe 8.5.0`

**BSD-3-Clause AND BSD-2-Clause**
`zstd-sys 2.2.1+zstd.1.6.0`

**BSD-3-Clause OR Apache-2.0**
`moxcms 0.8.2`, `pxfm 0.2.3`

**BSD-3-Clause OR MIT OR Apache-2.0**
`num_enum 0.7.6`, `num_enum_derive 0.7.6`

**CC0-1.0 OR MIT-0**
`ppmd-rust 1.4.1`

**CC0-1.0 OR MIT-0 OR Apache-2.0**
`constant_time_eq 0.6.2`

**ISC**
`libloading 0.8.9`

**MIT**
`block2 0.5.1`, `block2 0.6.2`, `calloop 0.13.0`, `calloop-wayland-source 0.3.0`, `cfg_aliases 0.2.2`, `dispatch 0.2.0`, `dlib 0.5.3`, `embed-resource 3.0.9`, `endi 1.1.1`, `fontconfig 0.11.0`, `generic-array 0.14.7`, `harfrust 0.16.2`, `libredox 0.1.17`, `lz4_flex 0.11.6`, `lz4_flex 0.14.0`, `memoffset 0.9.1`, `nix 0.32.0`, `objc-sys 0.3.5`, `objc2 0.5.3`, `objc2 0.6.4`, `objc2-app-kit 0.2.2`, `objc2-cloud-kit 0.2.2`, `objc2-contacts 0.2.2`, `objc2-core-data 0.2.2`, `objc2-core-image 0.2.2`, `objc2-core-location 0.2.2`, `objc2-encode 4.1.0`, `objc2-foundation 0.2.2`, `objc2-foundation 0.3.2`, `objc2-link-presentation 0.2.2`, `objc2-metal 0.2.2`, `objc2-quartz-core 0.2.2`, `objc2-symbols 0.2.2`, `objc2-ui-kit 0.2.2`, `objc2-uniform-type-identifiers 0.2.2`, `objc2-user-notifications 0.2.2`, `orbclient 0.3.55`, `phf 0.14.0`, `phf_generator 0.14.0`, `phf_macros 0.14.0`, `phf_shared 0.14.0`, `quick-xml 0.41.0`, `redox_syscall 0.4.1`, `redox_syscall 0.5.18`, `redox_syscall 0.8.1`, `sctk-adwaita 0.10.1`, `simd-adler32 0.3.9`, `slab 0.4.12`, `smithay-client-toolkit 0.19.2`, `strict-num 0.1.1`, `synstructure 0.13.2`, `tracing 0.1.44`, `tracing-attributes 0.1.32`, `tracing-core 0.1.36`, `twox-hash 2.1.2`, `uds_windows 1.2.1`, `vswhom 0.1.0`, `vswhom-sys 0.1.3`, `wayland-backend 0.3.17`, `wayland-client 0.31.15`, `wayland-csd-frame 0.3.0`, `wayland-cursor 0.31.14`, `wayland-protocols 0.32.13`, `wayland-protocols-plasma 0.3.12`, `wayland-protocols-wlr 0.3.12`, `wayland-scanner 0.31.11`, `wayland-sys 0.31.11`, `winnow 1.0.3`, `winreg 0.55.0`, `x11-dl 2.21.0`, `xcursor 0.3.12`, `xkbcommon-dl 0.4.2`, `yeslogic-fontconfig-sys 6.0.2`, `zbus 5.19.0`, `zbus-lockstep 0.5.2`, `zbus-lockstep-macros 0.5.2`, `zbus_macros 5.19.0`, `zbus_names 4.3.5`, `zbus_xml 5.2.1`, `zcheapstr 1.4.0`, `zip 9.10.1`, `zmij 1.0.21`, `zstd 0.13.3`, `zvariant 5.15.1`, `zvariant_derive 5.15.1`, `zvariant_utils 4.2.0`

**MIT OR Apache-2.0**
`accesskit 0.25.2`, `accesskit_atspi_common 0.21.2`, `accesskit_consumer 0.39.3`, `accesskit_ios 0.3.0`, `accesskit_macos 0.27.3`, `accesskit_unix 0.24.2`, `accesskit_windows 0.35.3`, `aes 0.8.4`, `aes 0.9.3`, `ahash 0.8.17`, `android-activity 0.6.2`, `anyhow 1.0.102`, `arrayvec 0.7.9`, `as-raw-xcb-connection 1.0.1`, `async-broadcast 0.7.2`, `async-recursion 1.2.0`, `async-trait 0.1.92`, `bitflags 2.13.0`, `block-buffer 0.10.4`, `block-buffer 0.12.1`, `block-padding 0.4.2`, `bumpalo 3.20.3`, `bzip2 0.6.1`, `cbc 0.2.1`, `cc 1.2.64`, `cfg-if 1.0.4`, `cipher 0.4.4`, `cipher 0.5.2`, `core-foundation 0.9.4`, `core-foundation-sys 0.8.7`, `core-graphics 0.23.2`, `core-graphics-types 0.1.3`, `cpubits 0.1.1`, `cpufeatures 0.2.17`, `cpufeatures 0.3.1`, `crc32fast 1.5.0`, `crossbeam-utils 0.8.21`, `crypto-common 0.1.7`, `crypto-common 0.2.2`, `deranged 0.5.8`, `digest 0.10.7`, `digest 0.11.3`, `displaydoc 0.2.6`, `enumflags2 0.7.12`, `enumflags2_derive 0.7.12`, `errno 0.3.14`, `fdeflate 0.3.7`, `find-msvc-tools 0.1.9`, `flate2 1.1.9`, `font-types 0.12.7`, `futures-core 0.3.32`, `futures-io 0.3.32`, `futures-macro 0.3.32`, `futures-task 0.3.32`, `futures-util 0.3.32`, `getrandom 0.3.4`, `getrandom 0.4.2`, `hashbrown 0.15.5`, `hashbrown 0.17.1`, `heck 0.5.0`, `hermit-abi 0.5.3`, `hex 0.4.3`, `hmac 0.12.1`, `hmac 0.13.0`, `hybrid-array 0.4.15`, `image 0.25.10`, `image-webp 0.2.5`, `inout 0.1.4`, `inout 0.2.2`, `itoa 1.0.18`, `jni 0.22.5`, `jni-macros 0.22.5`, `jni-sys 0.3.1`, `jni-sys 0.4.1`, `jni-sys-macros 0.4.1`, `jobserver 0.1.34`, `js-sys 0.3.102`, `leb128fmt 0.1.0`, `libc 0.2.186`, `log 0.4.32`, `memmap2 0.9.12`, `multiversion 0.9.0`, `multiversion-macros 0.9.0`, `ndk 0.9.0`, `ndk-context 0.1.1`, `ndk-sys 0.6.0+11769913`, `num-conv 0.2.2`, `num-traits 0.2.19`, `once_cell 1.21.4`, `ordered-stream 0.2.0`, `pbkdf2 0.13.0`, `percent-encoding 2.3.2`, `piper 0.2.5`, `pkg-config 0.3.33`, `png 0.18.1`, `powerfmt 0.2.0`, `prettyplease 0.2.37`, `proc-macro-crate 3.5.0`, `proc-macro2 1.0.106`, `quote 1.0.45`, `read-fonts 0.47.0`, `rustc_version 0.4.1`, `rustversion 1.0.22`, `scopeguard 1.2.0`, `semver 1.0.28`, `serde 1.0.228`, `serde_core 1.0.228`, `serde_derive 1.0.228`, `serde_json 1.0.150`, `serde_repr 0.1.20`, `serde_spanned 1.1.1`, `sha1 0.10.6`, `sha1 0.11.0`, `sha2 0.10.9`, `sha2 0.11.0`, `shlex 2.0.1`, `signal-hook-registry 1.4.9`, `simdutf8 0.1.5`, `skrifa 0.50.0`, `smallvec 1.15.2`, `smol_str 0.2.2`, `softbuffer 0.4.8`, `stable_deref_trait 1.2.1`, `static_assertions 1.1.0`, `syn 2.0.117`, `syn 3.0.10`, `sys-locale 0.3.2`, `tar 0.4.46`, `tempfile 3.27.0`, `thiserror 1.0.69`, `thiserror 2.0.18`, `thiserror-impl 1.0.69`, `thiserror-impl 2.0.18`, `time 0.3.49`, `time-core 0.1.9`, `time-macros 0.2.29`, `toml 1.1.2+spec-1.1.0`, `toml_datetime 1.1.1+spec-1.1.0`, `toml_edit 0.25.12+spec-1.1.0`, `toml_parser 1.1.2+spec-1.1.0`, `toml_writer 1.1.1+spec-1.1.0`, `ttf-parser 0.25.1`, `typed-path 0.13.0`, `typenum 1.20.1`, `unicode-bidi 0.3.18`, `unicode-segmentation 1.13.3`, `unicode-xid 0.2.6`, `unrar_sys 0.5.8`, `wasm-bindgen 0.2.125`, `wasm-bindgen-futures 0.4.75`, `wasm-bindgen-macro 0.2.125`, `wasm-bindgen-macro-support 0.2.125`, `wasm-bindgen-shared 0.2.125`, `web-sys 0.3.102`, `web-time 1.1.0`, `widestring 1.2.1`, `windows 0.62.2`, `windows-collections 0.3.2`, `windows-core 0.62.2`, `windows-future 0.3.2`, `windows-implement 0.60.2`, `windows-interface 0.59.3`, `windows-link 0.100.0`, `windows-link 0.101.0`, `windows-link 0.2.1`, `windows-numerics 0.3.1`, `windows-result 0.4.1`, `windows-strings 0.5.1`, `windows-sys 0.101.0`, `windows-sys 0.52.0`, `windows-sys 0.59.0`, `windows-sys 0.61.2`, `windows-targets 0.52.6`, `windows-threading 0.2.1`, `windows_aarch64_gnullvm 0.52.6`, `windows_aarch64_msvc 0.52.6`, `windows_i686_gnu 0.52.6`, `windows_i686_gnullvm 0.52.6`, `windows_i686_msvc 0.52.6`, `windows_x86_64_gnu 0.52.6`, `windows_x86_64_gnullvm 0.52.6`, `windows_x86_64_msvc 0.52.6`, `x11rb 0.13.2`, `x11rb-protocol 0.13.2`, `xattr 1.6.1`, `zstd-safe 7.2.4`

**MIT OR Apache-2.0 OR LGPL-2.1-or-later**
`r-efi 5.3.0`, `r-efi 6.0.0`

**MIT OR Apache-2.0 OR Zlib**
`cursor-icon 1.2.0`, `raw-window-handle 0.6.2`, `tiny-xlib 0.2.5`, `xkeysym 0.2.1`, `zune-core 0.5.5`, `zune-jpeg 0.5.17`

**MIT OR Zlib OR Apache-2.0**
`miniz_oxide 0.8.9`, `miniz_oxide 0.9.1`

**MIT/Apache-2.0**
`android_system_properties 0.1.5`, `bitflags 1.3.2`, `bzip2 0.4.4`, `bzip2-sys 0.1.13+1.0.8`, `core_detect 1.0.0`, `downcast-rs 1.2.1`, `filetime 0.2.29`, `foreign-types 0.5.0`, `foreign-types-macros 0.2.3`, `foreign-types-shared 0.3.1`, `id-arena 2.3.0`, `lzma-sys 0.1.20`, `plain 0.2.3`, `quick-error 2.0.1`, `scoped-tls 1.0.1`, `siphasher 1.0.3`, `version_check 0.9.5`, `winapi 0.3.9`, `winapi-i686-pc-windows-gnu 0.4.0`, `winapi-x86_64-pc-windows-gnu 0.4.0`, `xz2 0.1.7`

**Unicode-3.0**
`icu_collections 2.3.0`, `icu_locale_core 2.3.0`, `icu_locale_fallback 2.3.0`, `icu_locale_fallback_data 2.3.0`, `icu_provider 2.3.1`, `icu_segmenter 2.3.0`, `icu_segmenter_data 2.3.0`, `litemap 0.8.2`, `potential_utf 0.1.5`, `tinystr 0.8.4`, `writeable 0.6.4`, `yoke 0.8.3`, `yoke-derive 0.8.2`, `zerofrom 0.1.8`, `zerofrom-derive 0.1.7`, `zerotrie 0.2.5`, `zerovec 0.11.8`, `zerovec-derive 0.11.7`

**Unlicense OR MIT**
`byteorder-lite 0.1.0`, `memchr 2.8.2`

**Zlib**
`foldhash 0.1.5`, `foldhash 0.2.0`, `zlib-rs 0.6.7`

**Zlib OR Apache-2.0 OR MIT**
`bytemuck 1.25.0`, `bytemuck_derive 1.12.1`, `dispatch2 0.3.1`, `objc2-app-kit 0.3.2`, `objc2-core-foundation 0.3.2`, `objc2-core-graphics 0.3.2`, `objc2-core-text 0.3.2`, `objc2-io-surface 0.3.2`, `objc2-quartz-core 0.3.2`, `objc2-uniform-type-identifiers 0.3.2`

**bzip2-1.0.6**
`libbz2-rs-sys 0.2.5`

_Total: 427 third-party crates (all permissive or Unicode/Zlib; zero WebView/Tauri/GPL dependencies)._

## Notes

- **Apache-2.0** components: their `NOTICE` requirements are tracked in [`NOTICE`](NOTICE) and preserved in the respective crate sources.
- **Encrypted password vault (`ziplyn-desktop`)**: directly depends on `zeroize` (cross-platform), and on non-Windows targets / unit tests on `aes` (`MIT OR Apache-2.0`), `hmac` (`MIT OR Apache-2.0`), `sha2` (`MIT OR Apache-2.0`), `getrandom` (`MIT OR Apache-2.0`), and `subtle` (`BSD-3-Clause`), all already present in the resolved graph above.
- Full, verbatim license texts for every crate are retrievable from <https://crates.io> or via `cargo metadata`.
