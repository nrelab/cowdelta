mod diff;
mod engine;
mod error;
mod format;
mod fs_ops;

use clap::{Parser, Subcommand, ValueEnum};
use diff::DiffStrategy;
use engine::{
    apply_diff, create_diff, verify_diff, view_file, ApplyOptions, CreateOptions, VerifyOptions,
    ViewOptions,
};
use format::{CompressionKind, MAX_BLOCK_SIZE, MIN_BLOCK_SIZE};
use std::path::PathBuf;

#[derive(Parser)]
#[command(author, version, about = "Enhanced block-level file diff tool")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    Auto,
    Fiemap,
    Content,
}

impl From<ModeArg> for DiffStrategy {
    fn from(m: ModeArg) -> Self {
        match m {
            ModeArg::Auto => DiffStrategy::Auto,
            ModeArg::Fiemap => DiffStrategy::Fiemap,
            ModeArg::Content => DiffStrategy::Content,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum CompressionArg {
    None,
    Zstd,
}

impl From<CompressionArg> for CompressionKind {
    fn from(c: CompressionArg) -> Self {
        match c {
            CompressionArg::None => CompressionKind::None,
            CompressionArg::Zstd => CompressionKind::Zstd,
        }
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Create a block-level diff between target and optional base
    Create {
        diff_output: PathBuf,
        target_file: PathBuf,
        #[arg(long)]
        base: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = ModeArg::Auto)]
        mode: ModeArg,
        #[arg(long, value_enum, default_value_t = CompressionArg::None)]
        compress: CompressionArg,
        #[arg(
            long,
            default_value_t = 4096,
            value_parser = clap::value_parser!(u32).range(MIN_BLOCK_SIZE as i64..=MAX_BLOCK_SIZE as i64)
        )]
        block_size: u32,
        #[arg(long)]
        no_hash: bool,
        #[arg(long)]
        dry_run: bool,
        #[arg(long, short)]
        force: bool,
    },
    /// Apply a block-level diff atomically to recreate target
    Apply {
        diff_input: PathBuf,
        target_file: PathBuf,
        #[arg(long)]
        base: Option<PathBuf>,
        #[arg(long)]
        no_verify: bool,
        #[arg(long)]
        dry_run: bool,
        #[arg(long, short)]
        force: bool,
    },
    /// Verify integrity of a cowdelta file (and optionally base/target hashes)
    Verify {
        diff_input: PathBuf,
        #[arg(long)]
        base: Option<PathBuf>,
        #[arg(long)]
        target: Option<PathBuf>,
    },
    /// Inspect header, operations, or raw filesystem extents
    View {
        input: PathBuf,
        /// Hex offset to filter around (±window, default ±1 MiB)
        offset: Option<String>,
        #[arg(long, default_value_t = 1024 * 1024)]
        window: u64,
        #[arg(long)]
        json: bool,
    },
}

fn parse_hex_offset(s: &str) -> error::Result<u64> {
    let cleaned = s.trim_start_matches("0x").trim_start_matches("0X");
    u64::from_str_radix(cleaned, 16).map_err(|e| {
        error::CowDeltaError::InvalidArgument(format!("invalid hex offset '{s}': {e}"))
    })
}

fn main() {
    let cli = Cli::parse();
    let res = match cli.command {
        Commands::Create {
            diff_output,
            target_file,
            base,
            mode,
            compress,
            block_size,
            no_hash,
            dry_run,
            force,
        } => create_diff(CreateOptions {
            output: diff_output,
            target: target_file,
            base,
            strategy: mode.into(),
            compression: compress.into(),
            block_size,
            compute_hashes: !no_hash,
            dry_run,
            force,
        }),
        Commands::Apply {
            diff_input,
            target_file,
            base,
            no_verify,
            dry_run,
            force,
        } => apply_diff(ApplyOptions {
            input: diff_input,
            target: target_file,
            base,
            verify_hashes: !no_verify,
            dry_run,
            force,
        }),
        Commands::Verify {
            diff_input,
            base,
            target,
        } => verify_diff(VerifyOptions {
            input: diff_input,
            base,
            target,
        }),
        Commands::View {
            input,
            offset,
            window,
            json,
        } => match offset.as_deref().map(parse_hex_offset).transpose() {
            Ok(parsed) => view_file(ViewOptions {
                input,
                offset: parsed,
                window,
                json,
            }),
            Err(e) => Err(e),
        },
    };

    if let Err(err) = res {
        eprintln!("Error: {err}");
        std::process::exit(1);
    }
}
