# Security

What greetlock promises, and what it can't, is in [README.md](README.md#security) and [docs/design.md](docs/design.md).
Everything that breaks a promise is a vulnerability: seeing or using a locked session without the password, getting
another user's password or session, or getting root through the files in `dist/`.

Please report it privately with GitHub's "Report a vulnerability" on the Security tab, not in an issue.

The tests in `e2e/` try such things from outside, in virtual machines. A fix comes with one that failed before.
