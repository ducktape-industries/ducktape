//! `kept-rows [--as WORKSPACE] NODE CODE PROGRAM TABLE[=BLOBS]...`: decodes every row a node holds of
//! each table as CODE's interface declares it, and with `=BLOBS` every blob those ids name, asking as
//! WORKSPACE's identity key; exit 1 when one does not read or is missing, 2 on an error.
use std::process::ExitCode;

use kept_rows::{Count, Table, network_as_links_name_it, schema_of, tables};

use node_client::Client;
use node_home::Workspace;

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (workspace, args) = match args.as_slice() {
        [flag, dir, rest @ ..] if flag == "--as" => (Some(Workspace::at(dir)), rest),
        rest => (None, rest),
    };
    let [node, code, program, asked @ ..] = args else {
        return usage();
    };
    if asked.is_empty() {
        return usage();
    }
    let client = match workspace.map(|workspace| workspace.identity()) {
        None => Client::new(node.as_str()),
        Some(Ok(key)) => Client::new(node.as_str()).asking_as(key),
        Some(Err(error)) => {
            eprintln!("kept-rows: --as: {error}");
            return ExitCode::from(2);
        }
    };
    match run(&client, code, program, asked).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(error) => {
            eprintln!("kept-rows: {error}");
            ExitCode::from(2)
        }
    }
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: kept-rows [--as WORKSPACE] NODE CODE PROGRAM TABLE[=BLOBS]... (CODE a program's .wasm or its borsh schema)"
    );
    ExitCode::from(2)
}

async fn run(
    client: &Client,
    code: &str,
    program: &str,
    asked: &[String],
) -> kept_rows::Result<bool> {
    let bytes = std::fs::read(code).map_err(|error| format!("{code}: {error}"))?;
    let schema = schema_of(&bytes)?;
    println!("code {}", kept_rows::code_id(&bytes)?);
    let status = client
        .status()
        .await
        .map_err(|error| format!("status: {error}"))?;
    let network = network_as_links_name_it(&status.network, &status.genesis)?;
    println!("network {network} height {}", status.height);
    let running = client
        .programs()
        .await
        .map_err(|error| format!("programs: {error}"))?;
    if !running.keys().any(|id| id == program) {
        return Err(format!("the node runs no program {program}"));
    }
    let mut every_row_reads = true;
    for table in tables(&schema, asked)? {
        let counts = read(client, program, &schema, &table).await?;
        for count in counts {
            println!("{count}");
            every_row_reads &= count.unread == 0 && count.missing == 0;
        }
    }
    Ok(every_row_reads)
}

async fn read(
    client: &Client,
    program: &str,
    schema: &borsh::schema::BorshSchemaContainer,
    table: &Table<'_>,
) -> kept_rows::Result<Vec<Count>> {
    let mut rows = Count::named(&table.prefix);
    kept_rows::scan(client, program, &table.prefix, |key, value| {
        rows.saw(key, kept_rows::unread(schema, table.row, value));
    })
    .await?;
    let Some(blobs) = &table.blobs else {
        return Ok(vec![rows]);
    };
    let mut bodies = Count::named(&table.prefix);
    let mut ids = Vec::new();
    kept_rows::scan(client, program, blobs, |key, value| {
        ids.push((key.to_vec(), value.to_vec()));
    })
    .await?;
    for page in ids.chunks(abi::role::halo::MAX_PAGE as usize) {
        kept_rows::bodies(client, schema, table.row, page, &mut bodies).await?;
    }
    Ok(vec![rows, bodies])
}
