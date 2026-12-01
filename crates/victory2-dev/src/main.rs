//! What this machine's card does, in numbers this crate can stand behind.
//!
//!     cargo run --release -p victory2-dev
//!
//! Prints the device's node count and the copy engine's bandwidth at three sizes. The
//! numbers are the card's own time, measured from before the copies are sent to after
//! the fence says they are done.

fn main() -> windows::core::Result<()> {
    let device = victory2_dev::device()?;
    println!("device: {} node(s)", victory2_dev::nodes(&device));
    println!("{:>10}  {:>10}", "size", "copy GB/s");
    for megabytes in [4usize, 64, 256] {
        let bytes = megabytes * 1024 * 1024;
        // (Enough rounds that the fence's own cost does not dominate.)
        let rounds = (512 / megabytes as u32).max(1);
        let gb_s = victory2_dev::copy_gb_s(bytes, rounds)?;
        println!("{:>7} MB  {:>10.1}", megabytes, gb_s);
    }
    Ok(())
}