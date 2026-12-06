# CLI Commands

- `zz install [packages...]` (`zz i`): Install dependencies. Supports `-D/--dev`, `-g/--global`, `--frozen-lockfile`, `--production`, `--offline`, `--ignore-scripts`, `--force`, `--silent`, `--registry`.
- `zz remove <packages...>` (`rm`, `uninstall`, `un`): Remove packages from `package.json` and `node_modules` (supports `-g`).
- `zz run <script> [args...]` (`zz r`): Run a `package.json` script with `node_modules/.bin` in `PATH`.
- `zz <script|bin> [args...]`: Shorthand to run a `package.json` script or `node_modules/.bin` binary directly.
- `zz x <pkg> [args...]`: Download and execute an npm package binary.
- `zz create <template> [args...]`: Scaffold a project from `create-<template>`.
- `zz init [-y]`: Create a `package.json`.
- `zz publish [--tag <tag>] [--access <public|restricted>] [--dry-run]`: Publish to an npm registry.
- `zz audit [--json]`: Audit `zz.lockb` dependencies for security advisories.
- `zz lockfile [--json]`: Print `zz.lockb` in human-readable or JSON format.
- `zz trust`: Interactively review and trust blocked lifecycle scripts.
- `zz cache <dir|clean>`: Inspect or clear the global content-addressable store.
- `zz config <list|get <key>>`: Inspect resolved `.npmrc` and global configuration.
- `zz upgrade` updates the running ZZ executable to the latest stable GitHub release for its platform. It leaves the executable alone if the installed version is current or newer, and requires write access to the install location.

ZZ checks for a newer release during normal commands and prints a reminder on standard error after a successful command. It caches the latest version for up to 24 hours. Automatic checks are skipped in CI, for offline or silent installs, and for JSON output. Set `ZZ_NO_UPDATE_CHECK=1` to turn off automatic checks. An explicit `zz upgrade` always checks GitHub.
