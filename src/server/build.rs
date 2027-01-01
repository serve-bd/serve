/// A new file in migrations/ builds the program again.
fn main() {
    println!("cargo:rerun-if-changed=migrations");
}
