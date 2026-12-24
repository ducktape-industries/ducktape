//! What a command prints. A reader that closes its pipe, as `head` does, has read what it wanted: the
//! rest is dropped, and the command goes on to an end of its own. Each binary takes these macros in
//! place of std's, which panic there.
use std::fmt::Arguments;
use std::io::{ErrorKind, Result, Write as _};

pub fn print(words: Arguments<'_>) -> bool {
    is_read(std::io::stdout().write_fmt(words))
        .unwrap_or_else(|error| panic!("failed printing to stdout: {error}"))
}

pub fn emit(bytes: &[u8]) -> Result<bool> {
    let mut stdout = std::io::stdout().lock();
    is_read(stdout.write_all(bytes).and_then(|()| stdout.flush()))
}

fn is_read(written: Result<()>) -> Result<bool> {
    match written {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(false),
        Err(error) => Err(error),
    }
}

#[macro_export]
macro_rules! print {
    ($($words:tt)*) => {{
        $crate::out::print(::std::format_args!($($words)*));
    }};
}

#[macro_export]
macro_rules! println {
    () => {
        $crate::print!("\n")
    };
    ($($words:tt)*) => {
        $crate::print!("{}\n", ::std::format_args!($($words)*))
    };
}
