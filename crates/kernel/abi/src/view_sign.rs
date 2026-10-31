//! What a view's `key.sign` signs (J-389): the seated key signs under the one namespace `VIEW_SIGN`
//! over borsh(view id, purpose, message), so no view picks the namespace or another view's bytes, and
//! a program or a node checks the signature over the same bytes.
pub const VIEW_SIGN: &str = "ducktape/view-sign/v1";

pub fn statement(view: &str, purpose: &str, message: &[u8]) -> Vec<u8> {
    crate::encode(&(view.to_owned(), purpose.to_owned(), message.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_statement_is_each_field_length_prefixed_in_order() {
        let mut want = vec![9, 0, 0, 0];
        want.extend(b"chat-view");
        want.extend([14, 0, 0, 0]);
        want.extend(b"seal-device/v1");
        want.extend([2, 0, 0, 0, 1, 2]);
        assert_eq!(statement("chat-view", "seal-device/v1", &[1, 2]), want);
    }
}
