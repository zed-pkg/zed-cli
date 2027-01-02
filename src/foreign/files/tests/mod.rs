use super::*;

#[test]
fn a_login_goes_only_to_its_own_host() {
    let text = "# work\nmachine a.example login me password one\nmachine b.example\n  login you\n  password two\ndefault login any password three\n";
    let found = |host| netrc_login(text, host);
    assert_eq!(found("a.example"), Some(("me".into(), "one".into())));
    assert_eq!(found("b.example"), Some(("you".into(), "two".into())));
    assert_eq!(found("c.example"), None);
    assert_eq!(found("example"), None);
    let odd =
        "machine a.example login login password machine account x\nmachine b.example password";
    let found = |host| netrc_login(odd, host);
    assert_eq!(found("a.example"), Some(("login".into(), "machine".into())));
    assert_eq!(found("b.example"), None);
}

#[test]
fn a_file_keeps_a_plain_name() {
    assert_eq!(
        file_name("https://x.example/v1/libfoo.so.2?download=1").unwrap(),
        "libfoo.so.2"
    );
    for url in [
        "https://x.example/",
        "https://x.example/.bashrc",
        "https://x.example/a%2Fb",
    ] {
        assert!(file_name(url).is_err(), "{url}");
    }
}
