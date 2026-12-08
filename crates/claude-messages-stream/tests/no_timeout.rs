//! Proof that no whole-response `.timeout()` is ever set: clippy.toml bans
//! `reqwest::ClientBuilder::timeout` and `reqwest::RequestBuilder::timeout`
//! (`disallowed-methods`), and this test greps the library source.

#[test]
fn library_source_never_calls_dot_timeout() {
    let dir = format!("{}/src", env!("CARGO_MANIFEST_DIR"));
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "rs") {
            let text = std::fs::read_to_string(&path).unwrap();
            for (n, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                assert!(
                    !code.contains(".timeout("),
                    "{}:{}: `.timeout(` is forbidden: {line}",
                    path.display(),
                    n + 1
                );
            }
            checked += 1;
        }
    }
    assert!(checked >= 8, "scanned {checked} files");
}

#[test]
fn clippy_toml_bans_both_timeout_methods() {
    let text =
        std::fs::read_to_string(format!("{}/clippy.toml", env!("CARGO_MANIFEST_DIR"))).unwrap();
    assert!(text.contains("reqwest::ClientBuilder::timeout"));
    assert!(text.contains("reqwest::RequestBuilder::timeout"));
}
