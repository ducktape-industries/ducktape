use super::*;

#[test]
fn a_writer_held_past_the_end_cannot_delay_completion_or_extend_the_tail() {
    let (reader, mut writer) = io::pipe().unwrap();
    let (mut input, end) = Input::new(reader).unwrap();
    writer.write_all(b"a").unwrap();
    let mut first = [0];
    input.read_exact(&mut first).unwrap();
    assert_eq!(&first, b"a");
    writer.write_all(b"bcd").unwrap();
    end.tell().unwrap();
    input.read_exact(&mut first).unwrap();
    assert_eq!(&first, b"b");
    writer.write_all(b"late").unwrap();
    let mut tail = Vec::new();
    input.read_to_end(&mut tail).unwrap();
    assert_eq!(tail, b"cd");
    drop(writer);
}

#[test]
fn an_end_is_heard_while_a_process_being_started_holds_a_copy_of_its_pipe() {
    let (reader, mut writer) = io::pipe().unwrap();
    let (mut input, end) = Input::new(reader).unwrap();
    let copy = end.0.try_clone().unwrap();
    writer.write_all(b"a").unwrap();
    end.tell().unwrap();
    let mut first = [0];
    input.read_exact(&mut first).unwrap();
    writer.write_all(b"late").unwrap();
    let mut tail = Vec::new();
    input.read_to_end(&mut tail).unwrap();
    assert_eq!((&first, tail.as_slice()), (b"a", &b""[..]));
    drop((copy, writer));
}

#[test]
fn the_stamper_finishes_a_partial_line_even_with_an_open_writer() {
    let (reader, mut writer) = io::pipe().unwrap();
    let (input, end) = Input::new(reader).unwrap();
    writer.write_all(b"line\npartial").unwrap();
    end.tell().unwrap();
    let mut recorded = Vec::new();
    log::stamping(input, &mut recorded, || SystemTime::UNIX_EPOCH).unwrap();
    let text = String::from_utf8(recorded).unwrap();
    assert_eq!(log::unstamped(&text), "line\npartial");
    drop(writer);
}

#[test]
fn a_writer_can_close_before_the_keeper_finishes() {
    let (reader, writer) = io::pipe().unwrap();
    let (mut input, end) = Input::new(reader).unwrap();
    drop(writer);
    assert_eq!(input.read(&mut [0]).unwrap(), 0);
    drop(end);
}
