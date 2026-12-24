//! A process whose stdout nobody reads any more goes on, in a test that is alone in its process, since
//! it puts a closed pipe in stdout's place.
#![cfg(unix)]

#[test]
fn what_nobody_reads_is_dropped_and_the_command_goes_on() {
    let kept = rustix::io::dup(std::io::stdout()).unwrap();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    rustix::stdio::dup2_stdout(writer).unwrap();
    node_home::println!("to nobody");
    let is_line_read = node_home::out::print(format_args!("to nobody\n"));
    let are_bytes_read = node_home::out::emit(b"to nobody");
    rustix::stdio::dup2_stdout(kept).unwrap();
    assert!(!is_line_read);
    assert!(!are_bytes_read.unwrap());
}
