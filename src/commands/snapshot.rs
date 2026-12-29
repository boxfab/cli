use crate::cli::{
    Cli, SnapshotCommand, SnapshotCreateArgs, SnapshotDeleteArgs, SnapshotListArgs,
    SnapshotSubcommand,
};
use crate::client::BoxFabClient;
use crate::error::BoxFabError;
use crate::output::{format_bytes, format_unix_ts, print_json, print_kv, print_table};
use crate::types::CreateSnapshotRequest;

pub async fn run(
    cli: &Cli,
    client: &BoxFabClient,
    cmd: &SnapshotCommand,
) -> Result<(), BoxFabError> {
    match &cmd.command {
        SnapshotSubcommand::Create(args) => run_create(cli, client, args).await,
        SnapshotSubcommand::List(args) => run_list(cli, client, args).await,
        SnapshotSubcommand::Delete(args) => run_delete(cli, client, args).await,
    }
}

async fn run_create(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SnapshotCreateArgs,
) -> Result<(), BoxFabError> {
    let req = CreateSnapshotRequest {
        name: args.name.clone(),
        memory: !args.no_memory,
    };
    let snap = client.create_snapshot(&args.sandbox_id, &req).await?;
    if cli.json {
        print_json(&snap)?;
    } else {
        println!("Created reusable snapshot {}.", snap.snapshot_id);
        print_kv(&[
            ("Snapshot ID", snap.snapshot_id),
            ("Name", snap.name.unwrap_or_else(|| "-".to_owned())),
            ("Source Sandbox", snap.source_sandbox_id),
            ("Base Template", snap.base_template),
            (
                "Type",
                if snap.memory_captured {
                    "memory + disk"
                } else {
                    "disk only"
                }
                .to_owned(),
            ),
            ("Memory", format_bytes(snap.mem_bytes)),
            ("Disk", format_bytes(snap.disk_bytes)),
            ("Created", format_unix_ts(snap.created_at_unix)),
        ]);
    }
    Ok(())
}

async fn run_list(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SnapshotListArgs,
) -> Result<(), BoxFabError> {
    let snapshots = client
        .list_snapshots(args.sandbox.as_deref(), args.name.as_deref(), args.limit)
        .await?;

    if cli.json {
        print_json(&serde_json::json!({ "snapshots": snapshots }))?;
        return Ok(());
    }
    if snapshots.is_empty() {
        println!("No snapshots found.");
        return Ok(());
    }

    let rows: Vec<Vec<String>> = snapshots
        .iter()
        .map(|s| {
            vec![
                s.snapshot_id.clone(),
                s.name.clone().unwrap_or_else(|| "-".to_owned()),
                s.source_sandbox_id.clone(),
                if s.memory_captured {
                    "mem+disk"
                } else {
                    "disk"
                }
                .to_owned(),
                format_bytes(s.mem_bytes),
                format_bytes(s.disk_bytes),
                format_unix_ts(s.created_at_unix),
            ]
        })
        .collect();
    print_table(
        &[
            "SNAPSHOT ID",
            "NAME",
            "SOURCE SANDBOX",
            "TYPE",
            "MEMORY",
            "DISK",
            "CREATED",
        ],
        &rows,
    );
    Ok(())
}

async fn run_delete(
    cli: &Cli,
    client: &BoxFabClient,
    args: &SnapshotDeleteArgs,
) -> Result<(), BoxFabError> {
    client.delete_snapshot(&args.snapshot_id).await?;
    if cli.json {
        print_json(&serde_json::json!({
            "snapshot_id": args.snapshot_id,
            "deleted": true,
        }))?;
    } else {
        println!("Deleted snapshot {}.", args.snapshot_id);
    }
    Ok(())
}
