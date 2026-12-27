// Source lint: the modules an RPC request runs through name no lock and never read marshal's
// blocks, a handler takes the request context, never the daemon, which keeps no view while it waits,
// and the writer opens a close before it executes the block that stamps it.

const REQUEST_PATH: [&str; 30] = [
    "server.rs",
    "query.rs",
    "ctx.rs",
    "view.rs",
    "changes.rs",
    "pool.rs",
    "node_halo.rs",
    "relay.rs",
    "blocks.rs",
    "network.rs",
    "writer.rs",
    "lib.rs",
    "link.rs",
    "live/mod.rs",
    "live/table.rs",
    "live/lane.rs",
    "live/session.rs",
    "live/groups.rs",
    "live/grants.rs",
    "live/tracks.rs",
    "activity.rs",
    "snapshot.rs",
    "snapshot/keeper.rs",
    "snapshot/stream.rs",
    "standing.rs",
    "census.rs",
    "health.rs",
    "work.rs",
    "storage.rs",
    "fork.rs",
];

const LOCKS: [&str; 4] = ["Mutex", "RwLock", "Semaphore", ".lock("];

fn source(module: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join(module);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

#[test]
fn no_module_on_the_request_path_names_a_lock() {
    let named: Vec<(&str, &str)> = REQUEST_PATH
        .iter()
        .flat_map(|module| {
            let text = source(module);
            LOCKS
                .iter()
                .filter(move |lock| text.contains(**lock))
                .map(move |lock| (*module, *lock))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(named.is_empty(), "locks on the request path: {named:?}");
}

#[test]
fn no_module_on_the_request_path_reaches_marshal() {
    let reaching: Vec<(&str, &str)> = REQUEST_PATH
        .iter()
        .flat_map(|module| {
            let text = source(module);
            ["MarshalReader", "finalized.anchor(", "finalized.block("]
                .into_iter()
                .filter(move |name| text.contains(name))
                .map(move |name| (*module, name))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        reaching.is_empty(),
        "modules on the request path that ask marshal: {reaching:?}"
    );
}

#[test]
fn every_handler_takes_the_request_context_and_none_takes_the_daemon() {
    let server = source("server.rs");
    assert!(
        !server.contains("State<"),
        "a handler extracts router state instead of the request context"
    );
    let handlers: Vec<&str> = server
        .split("async fn ")
        .skip(1)
        .filter(|handler| {
            handler
                .split_once('(')
                .is_some_and(|(name, _)| name.ends_with("<E: Context>"))
        })
        .collect();
    assert!(!handlers.is_empty());
    let unbound: Vec<&str> = handlers
        .iter()
        .filter(|handler| {
            let arguments = handler.split(')').next().unwrap_or_default();
            !arguments.contains("Ctx<E>")
        })
        .map(|handler| handler.split('<').next().unwrap_or_default())
        .collect();
    assert!(
        unbound.is_empty(),
        "handlers without the context: {unbound:?}"
    );
}

#[test]
fn a_requests_context_keeps_none_of_the_nodes_state() {
    let ctx = source("ctx.rs");
    let (_, context) = ctx.split_once("struct Ctx<E: Context> {").unwrap();
    let (kept, _) = context.split_once('}').unwrap();
    let kept: Vec<&str> = kept
        .lines()
        .filter_map(|line| line.trim().split_once(": "))
        .map(|(_, held)| held.trim_end_matches(','))
        .collect();
    assert_eq!(
        kept,
        ["Arc<Daemon<E>>", "Asker"],
        "a view keeps on the disk all that blocks replace while a request waits, so its handler \
         takes one where it reads"
    );
}

const IN_TURNS: [&str; 8] = [
    "server.rs",
    "ctx.rs",
    "query.rs",
    "readers.rs",
    "retain.rs",
    "standing.rs",
    "admission.rs",
    "live/mod.rs",
];

#[test]
fn what_a_request_has_the_node_do_runs_in_its_askers_turns() {
    let bare: Vec<&str> = IN_TURNS
        .into_iter()
        .filter(|module| {
            let text = source(module);
            let mut offloads = text.match_indices("offload(");
            offloads.any(|(at, _)| !text[..at].ends_with('.')) || text.contains("spawn_blocking")
        })
        .collect();
    assert!(
        bare.is_empty(),
        "a request's work runs through `turns::Asker`, so one asker's never waits behind \
         another's: {bare:?}"
    );
}

const DISPATCHES: [(&str, &str); 11] = [
    ("live/table.rs", "match event {"),
    ("pool.rs", "let flow = match event {"),
    ("changes.rs", "let flow = match event {"),
    ("run.rs", "let flow = match event {"),
    ("run.rs", "match command {"),
    ("activity.rs", "let flow = match event {"),
    ("snapshot/keeper.rs", "match event {"),
    ("server.rs", "match heard {"),
    ("standing.rs", "let flow = match next {"),
    ("census.rs", "match heard {"),
    ("fork.rs", "let flow = match heard {"),
];

fn body_after(text: &str, head: &str) -> String {
    let start = text
        .find(head)
        .unwrap_or_else(|| panic!("no `{head}` to check"))
        + head.len();
    let mut depth = 1usize;
    let mut body = String::new();
    for c in text[start..].chars() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return body;
        }
        body.push(c);
    }
    panic!("`{head}` never closes");
}

#[test]
fn every_owner_task_dispatches_its_events_in_one_match_of_named_handlers() {
    let broken: Vec<(&str, &str, &str)> = DISPATCHES
        .iter()
        .flat_map(|(module, head)| {
            let body = body_after(&source(module), head);
            [
                ("_ =>", "a wildcard arm"),
                (" if ", "a match guard"),
                ("=> {", "a block arm"),
            ]
            .into_iter()
            .filter(move |(shape, _)| body.contains(shape))
            .map(move |(_, what)| (*module, *head, what))
        })
        .collect();
    assert!(
        broken.is_empty(),
        "dispatches that are not one match of named handlers: {broken:?}"
    );
}

#[test]
fn the_writer_opens_a_close_before_it_executes_the_block_that_stamps_it() {
    let applied = body_after(
        &source("run.rs"),
        "phases: &mut Phases,\n) -> Result<Flow> {",
    );
    let opens = applied.find(".opened_by(block, ").unwrap();
    let executes = applied.find("holding(writing, block)").unwrap();
    assert!(
        opens < executes,
        "a close is provable only once the block after it is executed"
    );
}
