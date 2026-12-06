# Getting Started with `zz`

## Installing `zz`

Run the installer for your platform:
- **macOS / Linux**: `curl -fsSL https://raw.githubusercontent.com/zz-pkg/zz/main/scripts/install.sh | sh`
- **Windows**: `irm https://raw.githubusercontent.com/zz-pkg/zz/main/scripts/install.ps1 | iex`

The installers add ZZ and the commands installed by `zz install -g` to your user PATH. On macOS and Linux, open a new shell after installing. On Windows, the installer also updates PATH for the PowerShell session that runs it.

Global package commands go in `~/.zz/bin` (usually `%USERPROFILE%\.zz\bin` on Windows). If you set `ZZ_INSTALL_DIR` to put the ZZ executable somewhere else, the installer adds both directories.

## First Project

```sh
mkdir my-app && cd my-app
zz init -y
zz install axios
zz run test
```

## Workspaces

Add `"workspaces": ["packages/*"]` to your root `package.json`. `zz install` automatically links workspace members into `node_modules` and resolves `workspace:*` references locally.
