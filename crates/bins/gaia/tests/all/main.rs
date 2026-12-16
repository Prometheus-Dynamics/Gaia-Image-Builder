//! The crate's integration tests, one binary: each module was a file of
//! its own under tests/.

mod acache;
mod addon;
mod cli;
mod disk;
mod dockerfile;
mod extends;
mod firmware_fleet;
mod gate_lanes;
mod gate_steps;
mod gate_target;
mod git_local;
mod git_objects;
mod guide;
mod input;
mod lib_tests;
mod lock_guard;
mod os;
mod perf;
mod prefetch;
mod qemu_board_sysfs;
mod qemu_riscv64;
mod qemu_runner;
mod qemu_virt_kernel;
mod recipes;
mod sizes;
mod source_rev;
mod test_bound;
mod trash;
mod unplaced;
mod validate;
