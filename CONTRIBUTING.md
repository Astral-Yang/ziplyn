# Contributing to Ziplyn

[CI](.github/workflows/ci.yml) lists the build and test commands. Run `python3 scripts/check-boundaries.py` to check dependencies and notices.

Keep archive safety checks in `ziplark-core` so every frontend shares them. Add a [regression test](crates/ziplark-core/tests/extraction_safety.rs) for extraction safety fixes. For new formats, include round-trip or read-only fixtures.

Keep blocking I/O off the UI thread, including calls through helpers. Prefer the existing Rust workers and wake the UI when results arrive.

Before release, record native desktop results for Linux, macOS and Windows, including DPI changes and opening external copies. On a clean Windows test account, check install, upgrade, uninstall and file associations. Test Explorer multi-selection separately for EXE and MSIX in both modern and classic menus. Restore the original integration state and flag untested combinations.

By contributing, you agree to license your contributions under the [MIT License](LICENSE).
