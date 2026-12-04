use std::{collections::HashMap, fs, path::PathBuf, process};

use fdt::Fdt;
use log::{error, info, trace};

use layoutflash::layout::{create_areas, layout_flash};

use crate::util::{
    analyze, compile_platform_dt, find_binutils_prefix_or_fail, get_cargo_cmd_in, get_stage_for,
    objcopy, objdump, platform_dir, target_bin, Stage,
};
use crate::{Cli, Commands, Env};

const ARCH: &str = "aarch64";

const IMAGE_BIN: &str = "oreboot-emulation-qemu-aarch64.bin";

const BT0_STAGE: &str = "bt0";
const PAYLOAD_STAGE: &str = "payload";

struct Stages {
    bt0: Stage,
}

pub(crate) fn execute_command(args: &Cli, dir: &PathBuf, features: Vec<String>) {
    let bt0 = get_stage_for(dir, BT0_STAGE);
    let stages = Stages { bt0 };

    match args.command {
        Commands::Make => {
            info!("Build oreboot image for QEMU AArch64");
            build(&args.env, dir, &stages, &features);
        }
        Commands::Analyze => {
            info!("Build and analyze bt0 stage");
            build_bt0(&args.env, dir, &stages.bt0);
            analyze(&args.env, &stages.bt0);
        }
        Commands::Asm => {
            info!("Disassemble bt0 stage");
            let binutils_prefix = find_binutils_prefix_or_fail(ARCH);
            objdump(&args.env, &stages.bt0, &binutils_prefix);
        }
        _ => {
            error!("command {:?} not implemented", args.command);
        }
    }
}

fn build_bt0(env: &Env, dir: &PathBuf, stage: &Stage) {
    trace!("build {}", stage.name);
    let binutils_prefix = find_binutils_prefix_or_fail(ARCH);
    let mut command = get_cargo_cmd_in(env, dir, BT0_STAGE, "build");
    let status = command.status().unwrap();
    trace!("cargo returned {status}");
    if !status.success() {
        error!("cargo build failed with {status}");
        process::exit(1);
    }
    objcopy(env, stage, &binutils_prefix, ARCH);
}

fn build_image(env: &Env, dir: &PathBuf, stages: &Stages) {
    let plat_dir = platform_dir(dir);
    let img_path = plat_dir.join(IMAGE_BIN);

    let dtb_path = compile_platform_dt(dir);
    let dtb = fs::read(dtb_path).expect("platform DTB");

    let fdt = Fdt::new(&dtb).unwrap();
    let areas = create_areas(&fdt).unwrap();

    let mut stage_bin_map = HashMap::from([(BT0_STAGE, target_bin(env, &stages.bt0))]);
    if let Some(payload) = &env.payload {
        stage_bin_map.insert(PAYLOAD_STAGE, PathBuf::from(payload));
    }

    if let Err(e) = layout_flash(&plat_dir, &img_path, areas, stage_bin_map) {
        error!("Error building image: {e}");
        process::exit(1);
    }

    println!("======= DONE =======");
    println!("Output file: {:?}", img_path.into_os_string());
}

fn build(env: &Env, dir: &PathBuf, stages: &Stages, _features: &[String]) {
    build_bt0(env, dir, &stages.bt0);
    build_image(env, dir, stages);
}
