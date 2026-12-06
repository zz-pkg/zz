use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "zz",
    version,
    about = "Ultra-fast npm-compatible package manager"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
pub enum Commands {
    #[command(about = "Upgrade ZZ to the latest stable release")]
    Upgrade,
    #[command(alias = "i", about = "Install packages into node_modules")]
    Install {
        #[arg(help = "Package specifiers (e.g. axios @org/pkg@next lodash@^4.17.0)")]
        packages: Vec<String>,
        #[arg(short = 'D', long, help = "Save to devDependencies")]
        dev: bool,
        #[arg(
            short = 'g',
            long,
            help = "Install packages globally into ~/.zz/global"
        )]
        global: bool,
        #[arg(long, help = "Custom npm registry URL (overrides .npmrc)")]
        registry: Option<String>,
        #[arg(long, default_value_t = 32, help = "Max concurrent tarball downloads")]
        concurrency: usize,
        #[arg(long, help = "Skip lifecycle scripts (preinstall/install/postinstall)")]
        ignore_scripts: bool,
        #[arg(
            short = 'f',
            long,
            help = "Force re-resolve and relink even if up to date"
        )]
        force: bool,
        #[arg(
            long,
            help = "Fail if zz.lockb is missing or out of sync with package.json"
        )]
        frozen_lockfile: bool,
        #[arg(long, visible_alias = "prod", help = "Skip devDependencies")]
        production: bool,
        #[arg(long, help = "Fail instead of fetching from the network")]
        offline: bool,
        #[arg(short = 's', long, help = "Suppress progress output")]
        silent: bool,
    },
    #[command(alias = "r", about = "Run a script defined in package.json")]
    Run {
        #[arg(help = "Script name from package.json")]
        script: String,
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            help = "Arguments passed to the script"
        )]
        args: Vec<String>,
    },
    #[command(aliases = ["rm", "uninstall", "un"], about = "Remove packages from package.json")]
    Remove {
        #[arg(required = true, help = "Package names to remove")]
        packages: Vec<String>,
        #[arg(short = 'g', long, help = "Remove globally installed packages")]
        global: bool,
    },
    #[command(about = "Create a new package.json in the current directory")]
    Init {
        #[arg(short = 'y', long, help = "Accept all defaults without prompting")]
        yes: bool,
    },
    #[command(about = "Inspect zz.lockb in human-readable format")]
    Lockfile {
        #[arg(long, help = "Print JSON instead of human-readable text")]
        json: bool,
    },
    #[command(about = "Execute a package binary from npm (like npx/bunx)")]
    X {
        #[arg(help = "Package specifier (e.g. prettier or cowsay@1.5.0)")]
        package: String,
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            help = "Arguments passed to the binary"
        )]
        args: Vec<String>,
    },
    #[command(about = "Scaffold a new project from an npm create-* template")]
    Create {
        #[arg(help = "Template name (e.g. vite, next-app, @scope/app)")]
        template: String,
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            help = "Arguments passed to the template"
        )]
        args: Vec<String>,
    },
    #[command(about = "Publish the current package to an npm-compatible registry")]
    Publish {
        #[arg(long, default_value = "latest", help = "Distribution tag")]
        tag: String,
        #[arg(
            long,
            default_value = "public",
            help = "Package access (public or restricted)"
        )]
        access: String,
        #[arg(long, help = "Pack and validate without uploading")]
        dry_run: bool,
    },
    #[command(about = "Check installed dependencies for known security vulnerabilities")]
    Audit {
        #[arg(long, help = "Output raw JSON audit report")]
        json: bool,
    },
    #[command(about = "Review and trust blocked package lifecycle scripts")]
    Trust {
        #[arg(help = "Optional package names to trust non-interactively")]
        packages: Vec<String>,
    },
    #[command(about = "Manage the global content-addressable package cache")]
    Cache {
        #[command(subcommand)]
        action: CacheAction,
    },
    #[command(about = "Inspect resolved configuration (.npmrc, global, env)")]
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    #[command(external_subcommand)]
    External(Vec<String>),
}

#[derive(Subcommand)]
pub enum CacheAction {
    #[command(about = "Print the global cache directory path")]
    Dir,
    #[command(about = "Remove all cached packages and manifests")]
    Clean,
}

#[derive(Subcommand)]
pub enum ConfigAction {
    #[command(about = "List all resolved configuration values")]
    List,
    #[command(about = "Get a specific configuration value")]
    Get { key: String },
}
