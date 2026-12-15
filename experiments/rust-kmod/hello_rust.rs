//! Minimal Rust-for-Linux module for feasibility probing.
//!
//! Mirrors samples/rust/rust_minimal.rs. The RfL API drifts between kernel
//! releases, so if the build fails on an API mismatch, update this file
//! against the runner kernel's samples/rust instead of concluding "Rust is
//! not possible".

use kernel::prelude::*;

module! {
    type: HelloRust,
    name: "hello_rust",
    author: "ci-os",
    description: "Rust-for-Linux feasibility probe",
    license: "GPL",
}

struct HelloRust {
    numbers: Vec<i32>,
}

impl kernel::Module for HelloRust {
    fn init(_module: &'static ThisModule) -> Result<Self> {
        let mut numbers = Vec::new();
        numbers.try_push(1)?;
        numbers.try_push(2)?;
        pr_info!("hello_rust: init\n");
        Ok(HelloRust { numbers })
    }
}

impl Drop for HelloRust {
    fn drop(&mut self) {
        pr_info!("hello_rust: exit ({} numbers)\n", self.numbers.len());
    }
}
