# Security policy

## Supported versions

StonyPerms is released as one family: [`stonyperms-gate`](https://github.com/andreisugu/stonyperms-gate),
[`stonyperms-java`](https://github.com/andreisugu/stonyperms-java) and this repository,
`stonyperms-pumpkin`. A release names the same version in all three, and only the newest line is
supported: currently **0.4.x**.

The version is derived from git and nothing stores it, so ask the build what it is:

```bash
./scripts/git-version.sh
```

On a running server, Pumpkin lists the component's version in its plugin list. A build
reporting `0.0.0-dev+g<sha>` was compiled from a commit no tag names, which means it is not a
release: reinstall from a tagged release before reporting, because there is no fixed version to
upgrade to. See [`docs/versioning.md`](docs/versioning.md).

## How to report a vulnerability

Report it privately through GitHub. Do not open a public issue, and do not post it in the
Discord.

- **Security** → **Report a vulnerability** on this repository, or open
  <https://github.com/andreisugu/stonyperms-pumpkin/security/advisories/new> directly.

Private vulnerability reporting is enabled on all three repositories, so the same form exists
on [`stonyperms-gate`](https://github.com/andreisugu/stonyperms-gate/security/advisories/new)
and [`stonyperms-java`](https://github.com/andreisugu/stonyperms-java/security/advisories/new).
Use the repository whose code is at fault; if the problem is in the protocol all three speak,
any of them works and it will be moved.

A report is easier to act on with:

- the version from above, and which component you installed — the default
  `stonyperms_pumpkin.wasm` or the `-sqlite` one — and whether it came from a release or from
  the rolling `nightly`;
- the `config.toml` in effect, with tokens and addresses redacted;
- the smallest sequence of commands that shows the problem, and what the server logged.

Never send a working write token. A token is the one thing this plugin handles that must not
travel in a report.

## What to expect

This is a small project, so the timing is best-effort rather than a service level. The order
is:

1. An acknowledgement that the report arrived.
2. An assessment of whether it is in scope, how severe it is, and which versions carry it.
3. A fix on `main`. Because the three repositories are released in lockstep, a fix here is
   usually tagged together with the two siblings, since the wire format they share is what
   changed.
4. An advisory published with the fix. The report stays private until then, so there is a
   window where the fix exists on `main` and the issue is not public yet; that is deliberate.

You are credited in the advisory unless you would rather not be.

## Out of scope

These are real problems, but this repository is not the place to fix them, and a report about
one will be closed with a pointer.

- **A token pasted into a config, committed, or shared.** The bridge reads its tokens from
  `config.toml` and from token files by design. A token in a public repository, a screenshot or
  a pasted log is a leaked credential: rotate it, do not report it.
- **A misconfigured host.** Port `8737` reachable from the internet, `write.enabled` turned on
  for a backend that only reads, a Gate bound to a public interface, or a capability granted to
  the component that it does not need — the adapter asks for `http.outbound`, `fs.read.data`
  and `fs.write.data`, and a host that grants more is the host's configuration. A finding that
  begins "with writes enabled and the port exposed" is a deployment choice, not a vulnerability
  in this code. [`docs/configuration.md`](docs/configuration.md) describes the safe form.
- **Vulnerabilities in Pumpkin itself.** This is a WebAssembly component that runs inside
  PumpkinMC; a flaw in the host, its plugin ABI, its console or its world handling belongs to
  [PumpkinMC](https://github.com/Pumpkin-MC/Pumpkin). The same goes for a behaviour that only
  appears when the host is older or newer than the range this repository supports.
- **Vulnerabilities in Gate, Paper, Fabric or Minecraft.** The siblings run on those platforms,
  and a flaw in a host cannot be patched from an adapter. Report it to the platform.
- **Third-party dependencies.** Anything coming from a crate in `Cargo.lock` — including
  `rusqlite` and the bundled SQLite C sources — is the upstream project's to fix: report it
  there, and open an issue here only when this repository needs to bump past a version that is
  still vulnerable.
