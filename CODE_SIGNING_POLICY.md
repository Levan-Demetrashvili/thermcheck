# Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by
[SignPath Foundation](https://signpath.org/).

*(Signing is being set up: releases up to and including v1.0 are not signed yet.)*

## What gets signed

Only files built from this repository by its public GitHub Actions workflow
([`.github/workflows/build.yml`](.github/workflows/build.yml)) are signed:

- `ThermCheck.exe`
- the installer, `ThermCheck-<version>-setup.exe`

Nothing built on a personal computer is ever signed, and ThermCheck contains no closed-source
components. Third-party code comes from open-source Rust crates, listed in [`Cargo.lock`](Cargo.lock).

## Team roles

| Role | Members |
|---|---|
| Committers and reviewers | [Levan-Demetrashvili](https://github.com/Levan-Demetrashvili) |
| Approvers | [Levan-Demetrashvili](https://github.com/Levan-Demetrashvili) |

Every signing request is approved by hand by an approver. All team members use multi-factor authentication
for GitHub and SignPath.

## Privacy

This program will not transfer any information to other networked systems unless specifically requested by
the user or the person installing or operating it.

ThermCheck reads its measurements from Windows on the local computer and stores them only in
`%APPDATA%\ThermCheck`. Its only network activity is listening on `127.0.0.1` (this computer only), so that
starting it a second time brings the running window forward.

## Reporting a problem

If you think a signed ThermCheck file is malicious, or was signed without following this policy, please open
an issue at <https://github.com/Levan-Demetrashvili/thermcheck/issues>.
