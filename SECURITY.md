# Security policy

## Reporting a vulnerability

Please report security issues privately through GitHub:
**Security → Report a vulnerability** on this repository. Do not open a public issue.

Include what you found, how to reproduce it, and which version or commit you tested.

## Scope

Space Weather Observatory is a local desktop app. It only reads public NOAA SWPC and
Helioviewer data over HTTPS from an allow-listed set of hosts, and stores its cache on your
machine. The browser demo is static files with a frozen dataset and no backend.
