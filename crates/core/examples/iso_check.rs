//! Usage : cargo run -p titus-core --example iso_check -- image.iso
fn main() {
    for path in std::env::args().skip(1) {
        let mut f = std::fs::File::open(&path).expect("ouverture");
        let info = titus_core::iso::analyze(&mut f).expect("analyse");
        println!("{path}\n  {info:?}\n  {}", info.verdict());
    }
}
