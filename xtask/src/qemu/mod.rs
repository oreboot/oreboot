use std::path::PathBuf;

use super::Cli;

mod aarch64;
mod riscv;

#[derive(Debug, Clone, Copy)]
pub enum Board {
    AArch64,
    RiscV,
}

impl Board {
    pub(crate) fn execute_command(self, command: &Cli, dir: &PathBuf, features: Vec<String>) {
        match self {
            Board::AArch64 => aarch64::execute_command(command, dir, features),
            Board::RiscV => riscv::execute_command(command, dir, features),
        }
    }
}
