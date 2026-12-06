//! Registry SID formatting and key path resolution helpers.

use std::fmt::Write as _;

const MAX_REG_PATH: usize = 2048;

/// Formats a Windows SID as a Wine `\Registry\User\S-...` hive prefix.
#[must_use]
pub fn format_user_sid(revision: u8, id_auth: [u8; 6], sub_authorities: &[u32]) -> String {
    let auth = u32::from_be_bytes([id_auth[2], id_auth[3], id_auth[4], id_auth[5]]);
    let mut out = format!("\\Registry\\User\\S-{revision}-{auth}");
    for sub in sub_authorities {
        let _ = write!(out, "-{sub}");
    }
    out
}

/// Resolves a host-recorded registry key path into an absolute NT registry path.
///
/// Keys starting with `\Registry\` (case-insensitive) are kept verbatim; all other keys are
/// prefixed with `user_prefix_fn()`. Returns `None` if the resolved path is empty or `>= 2048`
/// bytes, or if `user_prefix_fn()` returns `None`.
pub fn resolve_registry_path<F>(key: &[u8], user_prefix_fn: F) -> Option<Vec<u8>>
where
    F: FnOnce() -> Option<String>,
{
    let is_abs = key.len() >= 10 && key[..10].eq_ignore_ascii_case(b"\\Registry\\");
    let out = if is_abs {
        key.to_vec()
    } else {
        let prefix = user_prefix_fn()?;
        let total = prefix.len().checked_add(1)?.checked_add(key.len())?;
        if total >= MAX_REG_PATH {
            return None;
        }
        let mut buf = Vec::with_capacity(total);
        buf.extend_from_slice(prefix.as_bytes());
        buf.push(b'\\');
        buf.extend_from_slice(key);
        buf
    };
    if (1..MAX_REG_PATH).contains(&out.len()) {
        Some(out)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_standard_and_custom_sids() {
        assert_eq!(
            format_user_sid(1, [0, 0, 0, 0, 0, 5], &[21, 100, 200, 1000]),
            "\\Registry\\User\\S-1-5-21-100-200-1000"
        );
        assert_eq!(
            format_user_sid(1, [0xaa, 0xbb, 0x01, 0x02, 0x03, 0x04], &[]),
            "\\Registry\\User\\S-1-16909060"
        );
    }

    #[test]
    fn resolves_absolute_paths_without_calling_user_prefix() {
        let resolved = resolve_registry_path(b"\\registry\\Machine\\Software\\Valve", || {
            panic!("user_prefix_fn must not be called for absolute keys");
        });
        assert_eq!(
            resolved.as_deref(),
            Some(b"\\registry\\Machine\\Software\\Valve".as_slice())
        );
    }

    #[test]
    fn resolves_relative_paths_and_propagates_missing_prefix() {
        let resolved = resolve_registry_path(b"Software\\Valve\\Steam", || {
            Some("\\Registry\\User\\S-1-5-21-0-0-0-1000".to_owned())
        });
        assert_eq!(
            resolved.as_deref(),
            Some(b"\\Registry\\User\\S-1-5-21-0-0-0-1000\\Software\\Valve\\Steam".as_slice())
        );

        let empty_rel = resolve_registry_path(b"", || Some("\\Registry\\User\\S-1-5".to_owned()));
        assert_eq!(
            empty_rel.as_deref(),
            Some(b"\\Registry\\User\\S-1-5\\".as_slice())
        );

        assert_eq!(resolve_registry_path(b"Software\\Valve", || None), None);
    }

    #[test]
    fn enforces_2047_byte_upper_bound() {
        let mut max_abs = b"\\Registry\\".to_vec();
        max_abs.resize(2047, b'a');
        assert_eq!(
            resolve_registry_path(&max_abs, || None).as_deref(),
            Some(max_abs.as_slice())
        );

        let mut too_long_abs = b"\\Registry\\".to_vec();
        too_long_abs.resize(2048, b'a');
        assert_eq!(resolve_registry_path(&too_long_abs, || None), None);

        let prefix = "\\Registry\\User\\S-1-5";
        let max_rel_len = 2047 - prefix.len() - 1;
        let max_rel = vec![b'k'; max_rel_len];
        assert!(resolve_registry_path(&max_rel, || Some(prefix.to_owned())).is_some());

        let too_long_rel = vec![b'k'; max_rel_len + 1];
        assert_eq!(
            resolve_registry_path(&too_long_rel, || Some(prefix.to_owned())),
            None
        );
    }
}
