//! Encodings and digests (values.md, section 15.3), with the rows of the
//! evaluate cases `additions.yaml`.

use rcl_value::func::encoding as e;
use rcl_value::value::Value;
use rcl_value::{Code, Pos};

const AT: Pos = Pos(5);

fn s(t: &str) -> Value {
    Value::str(t)
}

fn b(data: &[u8]) -> Value {
    Value::bytes(data.to_vec())
}

#[test]
fn base64() {
    // additions.yaml: the examples of RFC 4648, the bytes that give + and
    // /, the UTF-8 encoding of a text, and no line breaks.
    let rows: [(&[u8], &str); 10] = [
        (b"", ""),
        (b"f", "Zg=="),
        (b"fo", "Zm8="),
        (b"foo", "Zm9v"),
        (b"foob", "Zm9vYg=="),
        (b"fooba", "Zm9vYmE="),
        (b"foobar", "Zm9vYmFy"),
        (&[0xFB, 0xFF], "+/8="),
        ("\u{E9}".as_bytes(), "w6k="),
        (
            b"The quick brown fox jumps over the lazy dog, again and again.",
            "VGhlIHF1aWNrIGJyb3duIGZveCBqdW1wcyBvdmVyIHRoZSBsYXp5IGRvZywgYWdhaW4gYW5kIGFnYWluLg==",
        ),
    ];
    for (data, text) in rows {
        assert_eq!(e::base64_encode(&b(data)), s(text), "{data:?}");
        assert_eq!(e::base64_decode(AT, &s(text)), Ok(b(data)), "{text:?}");
    }
    assert_eq!(
        e::base64_decode(AT, &s("AAF/gP8=")),
        Ok(b(&[0, 1, 0x7F, 0x80, 0xFF]))
    );
    // Texts that are not the one base64 form of bytes.
    for text in [
        "Zm8",
        "Zm9=",
        "Zm9v\nYmFy",
        " Zm9v",
        "-_8=",
        "Zg==Zg==",
        "Zm9*",
        "Zm9v ",
        "=",
        "Zg=",
        "Zg===",
        "Z===",
        "QR==",
    ] {
        let err = e::base64_decode(AT, &s(text)).expect_err(text);
        assert_eq!(
            (err.code, err.pos),
            (Code::CONVERSION_FAILED, AT),
            "{text:?}"
        );
    }
}

#[test]
fn hex() {
    // additions.yaml
    let rows: [(&[u8], &str); 4] = [
        (&[0, 1, 0x7F, 0x80, 0xFF], "00017f80ff"),
        ("\u{E9}".as_bytes(), "c3a9"),
        (b"", ""),
        (b"foobar", "666f6f626172"),
    ];
    for (data, text) in rows {
        assert_eq!(e::hex_encode(&b(data)), s(text), "{data:?}");
        assert_eq!(e::hex_decode(AT, &s(text)), Ok(b(data)), "{text:?}");
    }
    assert_eq!(e::hex_decode(AT, &s("C3A9")), Ok(b("\u{E9}".as_bytes())));
    assert_eq!(e::hex_decode(AT, &s("fBfF")), Ok(b(&[0xFB, 0xFF])));
    for text in [
        "abc",
        "zz",
        "c3 a9",
        "0xff",
        "\u{E9}",
        "+1",
        "1\n",
        "\u{FF11}0",
    ] {
        let err = e::hex_decode(AT, &s(text)).expect_err(text);
        assert_eq!(
            (err.code, err.pos),
            (Code::CONVERSION_FAILED, AT),
            "{text:?}"
        );
    }
}

#[test]
fn sha256() {
    // additions.yaml
    let rows: [(Value, &str); 6] = [
        (
            s(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        (
            s("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
        (
            s("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        ),
        (
            s("\u{E9}"),
            "4a99557e4033c3539de2eb65472017cad5f9557f7a0625a09f1c3f6e2ba69c4c",
        ),
        (
            b("\u{E9}".as_bytes()),
            "4a99557e4033c3539de2eb65472017cad5f9557f7a0625a09f1c3f6e2ba69c4c",
        ),
        (
            b(&[0xFF]),
            "a8100ae6aa1940d0b663bb31cd466142ebbdbd5187131b92d93818987832eb89",
        ),
    ];
    for (data, digest) in rows {
        assert_eq!(e::sha256(&data), s(digest), "{data:?}");
    }
    assert_eq!(e::sha256(&b(b"")), e::sha256(&s("")));
    let digest = e::sha256(&s("a longer text than the digest"));
    assert_eq!(digest.as_str().map(str::len), Some(64));
}
