use clap::Subcommand;
use duduclaw_core::error::{DuDuClawError, Result};
use duduclaw_gateway::channel_routes;
use std::path::PathBuf;

#[derive(Subcommand)]
pub(crate) enum RouteUpgradeCommands {
    /// Inspect legacy route settings in a quiescent copy. No gateway required.
    Preview {
        #[arg(long)]
        home: PathBuf,
        #[arg(long)]
        plan: Option<PathBuf>,
    },
    /// Publish a complete route plan after reviewing its preview digest.
    Apply {
        #[arg(long)]
        home: PathBuf,
        #[arg(long)]
        plan: PathBuf,
        #[arg(long)]
        confirm: String,
    },
    /// Restore the route snapshot from the most recent matching operation.
    Rollback {
        #[arg(long)]
        home: PathBuf,
        #[arg(long)]
        operation: String,
        #[arg(long)]
        revision: u64,
    },
    /// Read redacted control receipts awaiting review.
    ControlReceipts {
        #[arg(long)]
        home: PathBuf,
        #[arg(long)]
        event: Option<String>,
    },
    /// Read receipt usage, optionally previewing a capacity grant while offline.
    ControlReceiptCapacity {
        #[arg(long)]
        home: PathBuf,
        #[arg(long)]
        preview: bool,
    },
    /// Apply a reviewed capacity grant with the gateway stopped.
    ExtendControlReceiptCapacity {
        #[arg(long)]
        home: PathBuf,
        #[arg(long)]
        confirm: String,
    },
    /// Settle an event after checking its outcome at the provider. Gateway must be stopped.
    ReconcileControl {
        #[arg(long)]
        home: PathBuf,
        #[arg(long)]
        event: String,
        #[arg(long)]
        confirm: String,
        #[arg(long, value_parser = ["applied", "abandoned_not_applied"])]
        observed: String,
    },
}

pub(crate) fn run(command: RouteUpgradeCommands) -> Result<()> {
    if !crate::ai_session_guard::markers().is_empty() {
        return Err(DuDuClawError::Config(
            "請由主機管理員在自己的終端機執行路由升級。".into(),
        ));
    }
    let requires_current = matches!(&command, RouteUpgradeCommands::Apply { .. });
    let extends_capacity = matches!(
        &command,
        RouteUpgradeCommands::ExtendControlReceiptCapacity { .. }
    );
    let result = match command {
        RouteUpgradeCommands::Preview { home, plan } => {
            channel_routes::preview(&home, plan.as_deref())
        }
        RouteUpgradeCommands::Apply {
            home,
            plan,
            confirm,
        } => channel_routes::apply(&home, &plan, &confirm),
        RouteUpgradeCommands::Rollback {
            home,
            operation,
            revision,
        } => channel_routes::rollback(&home, &operation, revision),
        RouteUpgradeCommands::ControlReceipts { home, event } => {
            channel_routes::pending_control_receipts(&home, event.as_deref())
        }
        RouteUpgradeCommands::ControlReceiptCapacity { home, preview } => {
            channel_routes::preview_control_receipt_capacity(&home, preview)
        }
        RouteUpgradeCommands::ExtendControlReceiptCapacity { home, confirm } => {
            channel_routes::extend_control_receipt_capacity(&home, &confirm)
        }
        RouteUpgradeCommands::ReconcileControl {
            home,
            event,
            confirm,
            observed,
        } => channel_routes::reconcile_control_receipt(&home, &event, &confirm, &observed),
    }
    .map_err(DuDuClawError::Config)?;
    println!("{}", serde_json::to_string_pretty(&result)?);
    if extends_capacity && result["state"] == "superseded" {
        return Err(DuDuClawError::Config(
            "該容量回執已由後續操作取代，請重新預覽目前容量。".into(),
        ));
    }
    if requires_current && result["state"] != "current" {
        return Err(DuDuClawError::Config(
            "該操作的回執屬於先前版本，請依目前版本重新預覽。".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: RouteUpgradeCommands,
    }

    #[test]
    fn rm246_receipt_capacity_cli_requires_explicit_review_and_confirmation() {
        let monitor = [
            "route-upgrade",
            "control-receipt-capacity",
            "--home",
            "/synthetic",
        ];
        assert!(matches!(
            Cli::try_parse_from(monitor).unwrap().command,
            RouteUpgradeCommands::ControlReceiptCapacity { preview: false, .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(monitor.into_iter().chain(["--preview"]))
                .unwrap()
                .command,
            RouteUpgradeCommands::ControlReceiptCapacity { preview: true, .. }
        ));
        let extend = [
            "route-upgrade",
            "extend-control-receipt-capacity",
            "--home",
            "/synthetic",
        ];
        assert!(Cli::try_parse_from(extend).is_err());
        assert!(Cli::try_parse_from(extend.into_iter().chain(["--rows", "999999999"])).is_err());
        assert!(matches!(
            Cli::try_parse_from(extend.into_iter().chain(["--confirm", "candidate"]))
                .unwrap().command,
            RouteUpgradeCommands::ExtendControlReceiptCapacity { confirm, .. } if confirm == "candidate"
        ));
    }
}
