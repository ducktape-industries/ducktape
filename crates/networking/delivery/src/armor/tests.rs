use super::*;

fn file(len: usize) -> Vec<u8> {
    (0..len).map(|at| at as u8).collect()
}

#[test]
fn a_file_armors_at_sixty_four_columns_and_dearmors_back() {
    for len in [1, 47, 48, 49, 96, 1000] {
        let text = armor(&file(len));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.first(), Some(&BEGIN));
        assert_eq!(lines.last(), Some(&END));
        let encoded = &lines[1..lines.len() - 1];
        assert!(
            encoded[..encoded.len() - 1]
                .iter()
                .all(|line| line.len() == COLUMNS)
        );
        assert!(is_armored(&text));
        assert_eq!(dearmor(&text), Ok(file(len)));
    }
}

#[test]
fn armor_read_from_a_message_keeps_crlf_and_surrounding_space() {
    let text = armor(&file(200)).replace('\n', "\r\n");
    assert_eq!(dearmor(&format!("\n  {text}  \n")), Ok(file(200)));
}

#[test]
fn armor_that_breaks_the_strict_layout_is_refused() {
    let good = armor(&file(200));
    let short_inner = good.replacen("\n", "\n\n", 2);
    let no_end = good.replace(END, "");
    let wrong_head = good.replace("AGE ENCRYPTED FILE-----\n", "AGE FILE-----\n");
    let unpadded = armor(&file(2)).replace('=', "");
    for broken in [short_inner, no_end, wrong_head, unpadded, String::new()] {
        assert_eq!(dearmor(&broken), Err(Refused::Unarmored), "{broken:?}");
    }
}

#[test]
fn an_armored_file_to_two_recipients_opens_for_each() {
    let secrets = [[7u8; 32], [8u8; 32]];
    let recipients = secrets.map(|secret| crate::age::Recipient {
        key: crate::public(&secret),
        ephemeral_secret: [secret[0] + 2; 32],
    });
    let sealed = crate::age::seal(&recipients, &[5; 16], &[6; 16], b"hunter2").unwrap();
    let text = armor(&sealed);
    for secret in secrets {
        let opened = crate::age::open(&secret, &dearmor(&text).unwrap());
        assert_eq!(opened.as_deref(), Ok(&b"hunter2"[..]));
    }
}
