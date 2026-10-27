//! Runs one command under `sandbox::Rules` taken from its arguments, to try a real workload under
//! them: `confined --read PATH --write PATH --connect PORT -- PROGRAM ARGS...`.
use std::os::unix::process::CommandExt as _;

fn main() {
    let mut rules = sandbox::Rules::default();
    let mut args = std::env::args().skip(1);
    let mut command = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--read" => rules
                .read
                .push(args.next().expect("--read names a path").into()),
            "--write" => rules
                .write
                .push(args.next().expect("--write names a path").into()),
            "--connect" => rules.connect.push(
                args.next()
                    .expect("--connect names a port")
                    .parse()
                    .expect("a port is a number"),
            ),
            "--" => command.extend(args.by_ref()),
            other => panic!("{other} is no argument of confined"),
        }
    }
    let (program, rest) = command.split_first().expect("a command follows --");
    let confined = rules
        .confined()
        .unwrap_or_else(|refused| panic!("{refused}"));
    let error = confined.command(program).args(rest).exec();
    panic!("{program} does not start: {error}");
}
