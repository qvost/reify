//! Allocation-free admission for caller-supplied HTTP request headers.
use crate::ReifyError;

/// Maximum admitted fields, counting repeated names separately.
pub const MAX_HEADER_FIELDS: usize = 128;
/// Maximum sum of header name and value bytes, excluding HTTP framing.
pub const MAX_HEADER_BYTES: usize = 64 * 1024;

/// Reject excessive fields or name/value bytes before allocating wire headers.
/// Stops at the first excess; even an unbounded iterator visits at most 129 fields.
/// This checks resource limits only; callers still validate names and values.
pub fn check_header_limits<'a>(
    fields: impl IntoIterator<Item = (&'a str, &'a [u8])>,
) -> Result<(), ReifyError> {
    let mut remaining = MAX_HEADER_BYTES;
    for (index, (name, value)) in fields.into_iter().enumerate() {
        if index == MAX_HEADER_FIELDS {
            return Err(ReifyError::CapacityExceeded("HTTP request header fields"));
        }
        remaining = remaining
            .checked_sub(name.len())
            .and_then(|remaining| remaining.checked_sub(value.len()))
            .ok_or(ReifyError::CapacityExceeded("HTTP request header bytes"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_names_count_and_unbounded_sources_terminate() {
        assert!(check_header_limits(std::iter::repeat_n(("x", b"v".as_slice()), 128)).is_ok());
        assert!(matches!(
            check_header_limits(std::iter::repeat(("x", b"v".as_slice()))),
            Err(ReifyError::CapacityExceeded("HTTP request header fields"))
        ));
    }

    #[test]
    fn exact_byte_budget_accepts_empty_values_and_binary_octets() {
        let value = vec![0xff; MAX_HEADER_BYTES - 1];
        assert!(check_header_limits([("x", value.as_slice()), ("", b"")]).is_ok());
        assert!(matches!(
            check_header_limits([("xx", value.as_slice())]),
            Err(ReifyError::CapacityExceeded("HTTP request header bytes"))
        ));
        assert!(check_header_limits(std::iter::empty()).is_ok());
    }
}
