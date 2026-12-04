//! Check browser-generated JSON using the real firmware registry, admission
//! policy, parser and flash encoder, without invoking device commands.
use aardwolf::configuration::{manager, Capabilities};

fn main() {
    let directory = std::env::args().nth(1).expect("fixture directory");
    let mut count = 0;
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        if !name.ends_with(".caracal") {
            continue;
        }
        let caps = if name.starts_with("l4-") { Capabilities::L4 } else { Capabilities::U5 };
        let json = std::fs::read(&path).unwrap();
        let snapshot = manager().resolve(&json, &aardwolf::rpc::registry(), &caps)
            .unwrap_or_else(|error| panic!("{}: {:?}", name, error));
        snapshot.encode().unwrap_or_else(|error| panic!("{}: {:?}", name, error));
        count += 1;
    }
    assert!(count >= 24, "all profiles must be checked");
    println!("PASS: {} generated configurations accepted by firmware parser and flash encoder", count);
}
