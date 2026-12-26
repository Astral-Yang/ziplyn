# Security and reporting

Report vulnerabilities and signing concerns privately through [GitHub Security Advisories](https://github.com/Astral-Yang/ziplyn/security/advisories/new). Include the affected version, platform and a minimal reproduction. Omit passwords and private archives.

## Archive handling and privacy

[Extraction safety tests](crates/ziplark-core/tests/extraction_safety.rs) cover path traversal, link handling, resource limits and cleanup. Passwords stay in memory by default. Optional persistent storage uses an [OS-protected encrypted vault](crates/ziplyn-desktop/src/vault.rs). Ziplyn collects no telemetry. The optional [update check](crates/ziplyn-desktop/src/updates.rs) contacts GitHub Releases.

Security fixes target the active release branch.

## Code signing

Only tagged builds from the official [release workflow](.github/workflows/release.yml) qualify for signing. The maintainer (@Astral-Yang) reviews changes. Approvers must use MFA and verify the tag and build provenance before approval.

When configured, [SignPath.io](https://about.signpath.io/) provides free code signing for Windows releases with a certificate from [SignPath Foundation](https://signpath.org/). Microsoft signs Microsoft Store packages upon certification.
