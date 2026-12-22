use super::*;

#[test]
fn a_fingerprint_survives_its_text_form() {
    let fingerprint = Identity::generate().unwrap().fingerprint();
    let text = fingerprint.to_string();
    assert_eq!(text.len(), 64);
    assert_eq!(text.parse::<Fingerprint>().unwrap(), fingerprint);
    assert_eq!(
        text.to_uppercase().parse::<Fingerprint>().unwrap(),
        fingerprint
    );

    let mut bytes = [0; 32];
    bytes[0] = 0xa5;
    bytes[31] = 0x01;
    let expected = format!("a5{}01", "00".repeat(30));
    assert_eq!(Fingerprint(bytes).to_string(), expected);
}

#[test]
fn a_fingerprint_has_exactly_64_hex_digits() {
    let digits = "ab".repeat(32);
    for text in [
        String::new(),
        digits[1..].to_owned(),
        digits[2..].to_owned(),
        format!("{digits}a"),
        format!("{digits}ab"),
        format!(" {digits}"),
        format!("{digits}\n"),
        format!("g{}", &digits[1..]),
        // `u8::from_str_radix` would accept the sign.
        format!("+{}", &digits[1..]),
        // 64 bytes, but fewer characters.
        format!("é{}", &digits[2..]),
    ] {
        let error = text.parse::<Fingerprint>().unwrap_err().to_string();
        assert_eq!(
            error, "A certificate fingerprint must be exactly 64 hex digits",
            "{text:?}"
        );
    }
}

#[test]
fn an_identity_survives_its_secret_line() {
    let identity = Identity::generate().unwrap();
    let line = identity.to_secret_line();
    assert!(!line.contains('\n'));
    let read = Identity::from_secret_line(&line).unwrap();
    assert_eq!(read.fingerprint(), identity.fingerprint());
    assert_eq!(read.key.secret_der(), identity.key.secret_der());
}

#[test]
fn a_malformed_identity_is_refused_without_repeating_it() {
    let line = Identity::generate().unwrap().to_secret_line();
    let (certificate, key) = line.split_once(' ').unwrap();
    for text in [
        String::new(),
        " ".to_owned(),
        certificate.to_owned(),
        format!("{certificate} "),
        format!(" {key}"),
        format!("{certificate}  {key}"),
        format!("{line} 00"),
        line[..line.len() - 1].to_owned(),
        format!("{line}\n"),
        format!("{certificate} x{}", &key[1..]),
    ] {
        let error = Identity::from_secret_line(&text).err().expect("accepted");
        assert_eq!(
            format!("{error:?}").lines().next().unwrap(),
            "A tunnel identity must be a certificate and a key in hex"
        );
        assert!(!format!("{error:?}").contains(&key[..16]));
    }
}

#[tokio::test]
async fn a_certificate_with_another_key_is_refused_when_it_is_used() {
    let (first, second) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let (certificate, key) = (first.to_secret_line(), second.to_secret_line());
    let mixed = format!(
        "{} {}",
        certificate.split_once(' ').unwrap().0,
        key.split_once(' ').unwrap().1
    );
    let mixed = Identity::from_secret_line(&mixed).unwrap();
    let bind = (std::net::Ipv4Addr::LOCALHOST, 0).into();
    assert!(crate::client(bind, mixed, second.fingerprint()).is_err());
}
