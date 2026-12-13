//! POSIX shell quoting.

/// Single-quote `s` for sh/bash; embedded `'` becomes `'\''`.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_and_spaces() {
        assert_eq!(sh_quote("abc"), "'abc'");
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote(""), "''");
    }

    #[test]
    fn embedded_single_quote() {
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
    }

    #[test]
    fn metacharacters_stay_literal() {
        assert_eq!(sh_quote("$(rm -rf x); `y`"), "'$(rm -rf x); `y`'");
    }
}
