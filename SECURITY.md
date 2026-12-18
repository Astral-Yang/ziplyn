# Security Policy

Ziplyn treats all incoming archives as untrusted input. Security enforcement lives in **`ziplark-core`** so the desktop app, CLI, and MCP server share identical protections:

- **Zip Slip & link traversal guard**: Every format backend extracts through `safe_join` and `DestGuard`, rejecting `..`, root/drive prefixes, symlinks/hardlinks escaping the destination, and Windows NTFS Reparse Points (`FILE_ATTRIBUTE_REPARSE_POINT`).
- **Illegal & reserved filenames**: Cross-platform rejection of control characters, NTFS Alternate Data Streams (`:`), trailing dots/spaces, and Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`9`, `LPT1`–`9`).
- **Resource & Zip Bomb limits**: `ExtractLimits` bounds total extracted bytes (default 64 GiB), per-entry bytes (default 32 GiB), and entry count (default 1,000,000), cleaning up partial output on failure or cancellation.
- **No plaintext credential storage**: Desktop passwords live strictly in zeroized process memory (`SessionVault` backed by `zeroize::Zeroizing<String>`) and are never written to disk.
- **Zero telemetry**: Ziplyn makes zero outbound network requests.

For detailed audit notes, see [`docs/SECURITY.md`](docs/SECURITY.md).

## Supported Versions

Security fixes are applied to the active release branch (`1.0.x`).
