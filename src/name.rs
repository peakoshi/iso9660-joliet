use alloc::{string::String, string::ToString};

use crate::{Error, JolietEncoding, Namespace};

const INVALID: Error = Error::InvalidFormat("invalid file or directory identifier");

pub(crate) fn decode(
    raw: &[u8],
    namespace: Namespace,
    directory: bool,
) -> Result<Option<String>, Error> {
    let mut name = match namespace {
        Namespace::Primary if raw.is_ascii() => {
            core::str::from_utf8(raw).map_err(|_| INVALID)?.to_string()
        }
        Namespace::Primary => return Err(INVALID),
        Namespace::Joliet { encoding, .. } => decode_joliet(raw, encoding)?,
    };

    if !directory {
        if let Some((stem, version)) = name.rsplit_once(';') {
            if !version.bytes().all(|byte| byte.is_ascii_digit())
                || !version
                    .parse::<u16>()
                    .is_ok_and(|value| (1..=32_767).contains(&value))
            {
                return Err(INVALID);
            }
            let shortened = stem.strip_suffix('.').unwrap_or(stem).len();
            name.truncate(shortened);
        } else if namespace == Namespace::Primary && name.ends_with('.') {
            name.pop();
        }
    }

    Ok(is_component(&name).then_some(name))
}

fn decode_joliet(raw: &[u8], encoding: JolietEncoding) -> Result<String, Error> {
    if !raw.len().is_multiple_of(2) {
        return Err(INVALID);
    }
    let (pairs, _) = raw.as_chunks();
    let units = pairs.iter().copied().map(u16::from_be_bytes);
    match encoding {
        JolietEncoding::Ucs2 => units
            .map(|unit| char::from_u32(u32::from(unit)).ok_or(INVALID))
            .collect(),
        JolietEncoding::Utf16 => char::decode_utf16(units)
            .map(|value| value.map_err(|_| INVALID))
            .collect(),
    }
}

pub(crate) fn is_component(name: &str) -> bool {
    !name.is_empty()
        && name.encode_utf16().count() <= 255
        && !name.ends_with(['.', ' '])
        && !name.chars().any(|ch| {
            ch.is_control()
                || matches!(
                    ch,
                    '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | ';'
                )
        })
        && !is_device_name(name)
}

fn is_device_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        return true;
    }
    let Some(prefix) = stem.get(..3) else {
        return false;
    };
    (prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT"))
        && matches!(
            &stem[3..],
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_platform_reserved_file_names_and_traversal() {
        for name in [
            ".",
            "..",
            "a/b",
            "a\\b",
            "n\0ul",
            "x:stream",
            "LPT².txt",
            "aux .txt",
            "COM9",
            "CONIN$",
            "with dot.",
            "with space ",
        ] {
            assert!(!is_component(name), "{name:?}");
        }
        for name in [
            ".notes",
            "COM10",
            "cóm1",
            "LPT.txt",
            "space here.txt",
            "東京",
        ] {
            assert!(is_component(name), "{name:?}");
        }
    }

    #[test]
    fn strips_only_legal_version_suffixes_before_name_validation() {
        assert_eq!(
            decode(b"EXTENSIONLESS.;32767", Namespace::Primary, false)
                .unwrap()
                .as_deref(),
            Some("EXTENSIONLESS")
        );
        for raw in [b"NAME.;0".as_slice(), b"NAME.;32768", b"NAME.;+1"] {
            assert_eq!(decode(raw, Namespace::Primary, false), Err(INVALID));
        }
        for raw in [b"..;1".as_slice(), b"NAME.;1;2"] {
            assert_eq!(decode(raw, Namespace::Primary, false), Ok(None));
        }
        assert_eq!(decode(b"NAME;1", Namespace::Primary, true), Ok(None));
    }
}
