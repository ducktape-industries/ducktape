// Source lint: every route the node's own router serves is in one of the lists that say who it
// answers, but a founding's channel, which only its setup code opens. What answers anyone, and what
// answers whoever is linked with the node by itself, is named here too, so it is widened on purpose. A
// handler judged by what its request names, by who asks, or by who signed the put it opens with, asks
// the judge, itself or in a function of the server it hands the whole ask to. Every tell has a route, which reads
// its ask alone, so a client that carries one unread has the node do nothing but answer.

const ANYONE: [(&str, &[&str]); 4] = [
    (
        "answered_to_anyone",
        &[
            "route::STATUS",
            "route::CAPABILITIES",
            "route::CONSENT",
            "route::SUBMIT",
            "route::HEADS",
            "route::ACCESS",
            "route::CARD",
            "route::MEET",
        ],
    ),
    (
        "to_whoever_is_linked_with",
        &[
            "route::NETWORK",
            "tells::Network::ROUTE",
            "route::HALO_DOOR",
            "route::LISTED",
            "route::BLOBS_HOLD",
            "route::ADMIN",
            "route::P2P",
            "live_wire::PORT_ROUTE",
            "live_wire::ROUTE",
        ],
    ),
    ("fork_steps", &["route::FORK_AS", "route::FORK_ADVANCE"]),
    ("router", &["halo::RELAY_ROUTE", "halo::SEEN_ROUTE"]),
];

const JUDGED: [(&str, &str); 3] = [
    ("blob_reads", "judged_as_blobs(daemon, blob_reads())"),
    ("chain_reads", "judged_as_the_chain(daemon, chain_reads())"),
    ("copies", "judged_as_the_chain(daemon, copies())"),
];

/// Those judged by what they name, by who asks, and by who signed the put they open with.
const ASKING: [&str; 3] = ["judged_by_what_they_name", "judged_by_who_asks", "uploads"];

const JUDGES: [&str; 6] = [
    "admitted(&ctx, ",
    "crate::readers::",
    "watched(ctx, ",
    "ctx.query(",
    "ctx.scan(",
    "ctx.scan_pinned(",
];

fn server() -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/server.rs");
    let source = std::fs::read_to_string(path).unwrap();
    let (served, _tests) = source.split_once("\n#[cfg(test)]\n").unwrap();
    served.to_owned()
}

fn functions(source: &str) -> Vec<(&str, &str)> {
    let starts = source
        .match_indices("fn ")
        .map(|(at, _)| at)
        .filter(|at| source[..*at].ends_with(['\n', ' ']));
    starts
        .filter_map(|at| {
            let text = &source[at + "fn ".len()..];
            let name = text.split(['<', '(']).next()?;
            let line = source[..at].rfind('\n').map_or(0, |at| at + 1);
            let indent = source[line..].len() - source[line..].trim_start().len();
            let end = format!("\n{}}}", &source[line..line + indent]);
            let body = text.find(&end).map_or(text, |end| &text[..end]);
            Some((name, body))
        })
        .collect()
}

fn routed(body: &str) -> Vec<(&str, &str)> {
    body.split(".route(")
        .skip(1)
        .filter(|routed| !routed.starts_with(')'))
        .map(|routed| {
            let path = routed
                .split([',', '\n', ' ', ')'])
                .find(|word| word.contains("route::") || word.contains("ROUTE"))
                .unwrap_or_else(|| panic!("no path in {routed}"));
            let handler = routed
                .split_once("get(")
                .or_else(|| routed.split_once("post("))
                .map(|(_, handler)| handler.split(['<', ')', ':']).next().unwrap())
                .unwrap_or_else(|| panic!("no handler in {routed}"));
            (path, handler)
        })
        .collect()
}

fn asks_a_judge(body: &str, functions: &[(&str, &str)]) -> bool {
    let handed_on = |name: &str| {
        let calls = [format!(" {name}(ctx, "), format!(" {name}(&ctx, ")];
        calls.iter().any(|call| body.contains(call))
    };
    let asks_there = |(name, body): &(&str, &str)| handed_on(name) && asks_a_judge(body, functions);
    JUDGES.iter().any(|judge| body.contains(judge)) || functions.iter().any(asks_there)
}

#[test]
fn every_route_is_listed_by_who_it_answers() {
    let source = server();
    let functions = functions(&source);
    let api = functions.iter().find(|(name, _)| *name == "api").unwrap().1;
    for (name, body) in &functions {
        let routes: Vec<&str> = routed(body).into_iter().map(|(path, _)| path).collect();
        let judged = JUDGED.iter().find(|(list, _)| list == name);
        let anyone = ANYONE.iter().find(|(list, _)| list == name);
        match (routes.is_empty(), judged, anyone) {
            (true, _, _) => {}
            (false, Some((_, layered)), _) => {
                assert!(api.contains(layered), "{name} is not judged")
            }
            (false, None, Some((_, named))) => assert_eq!(routes, *named, "{name} answers anyone"),
            (false, None, None) => assert!(ASKING.contains(name), "{name} routes {routes:?}"),
        }
    }
}

#[test]
fn a_handler_judged_by_what_its_request_names_or_who_signed_it_asks_the_judge() {
    let source = server();
    let functions = functions(&source);
    let body_of = |named: &str| functions.iter().find(|(name, _)| *name == named).unwrap().1;
    for list in ASKING {
        let handlers = routed(body_of(list));
        assert!(!handlers.is_empty());
        for (path, handler) in handlers {
            let asks = asks_a_judge(body_of(handler), &functions);
            assert!(asks, "{path} is answered by {handler}, which asks no judge");
        }
    }
}

#[test]
fn every_tell_has_a_route_and_its_handler_reads_nothing_but_the_ask() {
    let source = server();
    let functions = functions(&source);
    let routes: Vec<(&str, &str)> = functions
        .iter()
        .flat_map(|(_, body)| routed(body))
        .filter_map(|(path, handler)| {
            let tell = path.strip_prefix("tells::")?.strip_suffix("::ROUTE")?;
            Some((tell, handler))
        })
        .collect();
    let mut standing: Vec<String> = routes.iter().map(|(tell, _)| tell.to_lowercase()).collect();
    let mut named: Vec<String> = node_client::wire::tells::NAMES
        .iter()
        .map(|name| name.replace('_', ""))
        .collect();
    standing.sort();
    named.sort();
    assert_eq!(standing, named);
    for (tell, handler) in routes {
        let (_, body) = functions.iter().find(|(name, _)| *name == handler).unwrap();
        let (signature, _) = body.split_once(" {").unwrap();
        let reads = signature.contains("Capped") || signature.contains("Request");
        assert!(!reads, "{handler} reads more than its ask");
        assert!(
            signature.ends_with(&format!("-> Told<tells::{tell}>")),
            "{handler} is no handler of what {tell} tells: {signature}"
        );
    }
}
