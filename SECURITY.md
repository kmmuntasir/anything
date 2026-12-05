# Security Policy

## Supported versions

Only the latest release gets fixes. Upgrade with `sudo apt update && sudo apt upgrade`.

## Reporting a vulnerability

**Do not report security vulnerabilities through public GitHub issues.**

Report them privately through
[GitHub security advisories](https://github.com/kmmuntasir/anything/security/advisories/new),
or email [kmmuntasir@gmail.com](mailto:kmmuntasir@gmail.com) with the subject line
`Anything Security: <brief description>`.

Include:

- Description of the vulnerability
- Steps to reproduce
- Affected versions
- Potential impact

You should receive a response within 48 hours. If the issue is confirmed, a fix will be
prioritized and a GitHub Security Advisory may be published.

## Security model

- Anything runs as your user and never needs root. It reads only file names and metadata,
  never file contents.
- It indexes the names on every mounted local file system it can read and stores them in
  `~/.cache/anything/index.bin`. That file gets your default permissions (umask), like any
  other file in your home folder.
- It makes no network connections.
- Packages in the APT repository are signed with the Anything Release Key, fingerprint
  `3D10301AF0786A7DAF41E35D74414976393D531E`.
