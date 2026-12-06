# Getting Started with `zz`

## Installing `zz`

Run the installer for your platform:
- **macOS / Linux**: `curl -fsSL https://raw.githubusercontent.com/zz-pkg/zz/main/scripts/install.sh | sh`
- **Windows**: `irm https://raw.githubusercontent.com/zz-pkg/zz/main/scripts/install.ps1 | iex`

## First Project

```sh
mkdir my-app && cd my-app
zz init -y
zz install axios
zz run test
```

## Workspaces

Add `"workspaces": ["packages/*"]` to your root `package.json`. `zz install` automatically links workspace members into `node_modules` and resolves `workspace:*` references locally.
