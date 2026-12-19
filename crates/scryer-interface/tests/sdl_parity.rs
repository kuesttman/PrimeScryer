//! Temporary, only on a disposable ci/ ref: the SDL the export binary prints
//! against the checked-in api/graphql/schema.graphql.

#[test]
fn exported_sdl_matches_the_checked_in_schema() {
    let mut sdl = scryer_interface::export_schema_sdl();
    if !sdl.ends_with('\n') {
        sdl.push('\n');
    }
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../api/graphql/schema.graphql");
    let file = std::fs::read_to_string(path).expect("the checked-in schema");
    let generated = std::env::temp_dir().join("psc28b-generated.graphql");
    std::fs::write(&generated, &sdl).expect("the generated schema");
    let diff = std::process::Command::new("diff")
        .arg("-u")
        .arg(path)
        .arg(&generated)
        .output()
        .expect("diff runs");
    let text = String::from_utf8_lossy(&diff.stdout);
    let lines: Vec<&str> = text.lines().collect();
    println!("SDL-PARITY diff lines: {}", lines.len());
    for line in lines.iter().take(600) {
        println!("SDL-PARITY {line}");
    }
    assert_eq!(sdl == file, true, "the generated SDL differs; see SDL-PARITY lines");
}
