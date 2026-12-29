# Reporting a security vulnerability

[Report a vulnerability in lspcheck privately on GitHub](https://github.com/SaltedTan/lspcheck/security/advisories/new).
You can also open the repository's **Security** tab and choose **Report a vulnerability**.
Keep details out of public issues, pull requests and CI logs while the report is being assessed.

Include the lspcheck version or commit, operating system, what someone could do with the problem, and the
smallest example that reproduces it. If it involves a language server, include its name and version.
Use invented data even in a private report.

## Sharing evidence safely

Transcripts can contain workspace files, binary contents, settings and messages in both directions.
Removing a path from a transcript can still leave the file's contents in it. Reproduce the problem in a
small disposable project and share only the relevant excerpt. Check commands, reports and screenshots for
tokens, private paths and source code. If a credential was exposed, revoke or rotate it.

A server command or profile can run a program on your machine. Inspect commands and profiles from other
people before using them, and only replay transcripts you trust.

For an ordinary bug, such as a verdict you think is wrong, [open an issue](https://github.com/SaltedTan/lspcheck/issues/new/choose).
If the vulnerability is in a language server, use that project's private reporting process.
