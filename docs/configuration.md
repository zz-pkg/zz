# Configuration

`zz` loads configuration in the following order (later overrides earlier):
1. `~/.npmrc`
2. `~/.zzrc` / `~/.tyrc`
3. `<project>/.npmrc`
4. Environment variables (`npm_config_registry`, `ZZ_REGISTRY`, `TY_REGISTRY`, `ZZ_CACHE_DIR`, `npm_config_ignore_scripts`)
5. CLI flags (`--registry`, `--ignore-scripts`)

## Supported `.npmrc` Keys
- `registry=https://registry.npmjs.org`
- `@scope:registry=https://npm.pkg.github.com`
- `//npm.pkg.github.com/:_authToken=${GITHUB_TOKEN}`
- `ignore-scripts=true`
- `strict-ssl=false`
- `cache=/path/to/store`
