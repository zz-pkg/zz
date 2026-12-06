# zz

A fast, drop-in npm package manager written in Rust.

`zz` keeps a global content-addressable store, uses a binary lockfile (`zz.lockb`), and hard-links packages straight into `node_modules` instead of copying files around. On warm installs it's faster than Bun.

## Install

**macOS & Linux** (including musl/Alpine, x64 & ARM64):
```sh
curl -fsSL https://raw.githubusercontent.com/zz-pkg/zz/main/scripts/install.sh | sh
```

**Windows (PowerShell)** (x64 & ARM64):
```powershell
irm https://raw.githubusercontent.com/zz-pkg/zz/main/scripts/install.ps1 | iex
```

**GitHub Actions**:
```yaml
- uses: zz-pkg/action-setup@v1
- run: zz install --frozen-lockfile
```

**From source**:
```sh
cargo install --path crates/zz-cli
```

## Usage

Run `zz upgrade` to replace the running ZZ executable with the latest stable GitHub release. When ZZ detects a newer version after a command, it prints a reminder to run `zz upgrade`.

```sh
zz init -y                  # create package.json
zz i axios prettier         # install packages
zz i -D typescript          # save to devDependencies
zz i -g prettier            # install globally
zz rm axios                 # remove package + unused transitive deps
zz prettier --write .       # run a binary from node_modules/.bin
zz test                     # run a script from package.json
zz x cowsay "hello"         # run an npm package without installing it
zz create vite my-app       # scaffold from create-* templates
zz trust                    # review & allow blocked lifecycle scripts
zz audit                    # check for security advisories
zz publish --dry-run        # pack and check before publishing
```

## Docs

- [Getting Started](docs/getting-started.md)
- [Commands](docs/commands.md)
- [Configuration](docs/configuration.md)

## Contributing

See the [contribution guide](CONTRIBUTING.md), [code of conduct](CODE_OF_CONDUCT.md), and [security policy](SECURITY.md). Maintainers can follow the [GitHub repository setup guide](docs/github-setup.md).

## License

[MIT](LICENSE)
