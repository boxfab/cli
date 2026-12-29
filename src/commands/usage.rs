use serde::Serialize;

use crate::cli::{Cli, UsageArgs};
use crate::client::BoxFabClient;
use crate::error::BoxFabError;
use crate::output::{format_bytes, print_json, print_kv};
use crate::types::{TenantBillingReport, TenantUsageReport};

#[derive(Debug, Serialize)]
struct UsageOutput {
    usage: TenantUsageReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    billing: Option<TenantBillingReport>,
}

pub async fn run(cli: &Cli, client: &BoxFabClient, args: &UsageArgs) -> Result<(), BoxFabError> {
    if let Some(month) = args.month.as_deref() {
        validate_year_month(month)?;
    }

    let usage = client.get_usage(args.month.as_deref()).await?;
    let billing = client.get_billing_if_available(args.month.as_deref()).await;

    if cli.json {
        print_json(&UsageOutput { usage, billing })?;
        return Ok(());
    }

    let mut rows = vec![
        ("Month", usage.month.clone()),
        ("Tenant ID", usage.tenant_id.clone()),
        (
            "Consumed vCPU",
            format!("{:.4} vCPU-hours", usage.consumed_vcpu_hours),
        ),
        (
            "Provisioned vCPU",
            format!("{:.4} vCPU-hours", usage.allocated_vcpu_hours),
        ),
        (
            "Plugged RAM",
            format!("{:.4} GiB-hours", usage.allocated_mem_gib_hours),
        ),
        (
            "Active RAM",
            format!("{:.4} GiB-hours", usage.active_mem_gib_hours),
        ),
        (
            "Storage",
            format!("{:.4} GiB-months", usage.storage_gib_months),
        ),
        ("Egress", format_bytes(usage.egress_bytes)),
        (
            "Peak Sandboxes",
            format!(
                "{} running / {} paused",
                usage.peak_running_sandboxes, usage.peak_paused_sandboxes
            ),
        ),
        ("Shared Usage", format!("${}", usage.shared_usage_usd)),
        (
            "Dedicated Hosts",
            format!("${}", usage.dedicated_subscription_usd),
        ),
        ("Tier Base Fee", format!("${}", usage.tier_base_fee_usd)),
        (
            "Estimated Total",
            format!("${} USD", usage.estimated_total_usd),
        ),
    ];

    if let Some(ref b) = billing {
        rows.push(("Billing Mode", b.billing_mode.clone()));
        rows.push(("Burn Rate", format!("${}/day", b.burn_rate_usd_per_day)));
        if let Some(ref credits) = b.credits {
            rows.push((
                "Credits Remaining",
                format!(
                    "${} / ${} ({:.1}% used, {})",
                    credits.remaining_usd,
                    credits.total_credits_usd,
                    credits.utilization_pct,
                    credits.alert_state
                ),
            ));
        }
    }

    print_kv(&rows);
    Ok(())
}

/// Validates that `raw` matches `YYYY-MM` with month in `01..=12`.
pub fn validate_year_month(raw: &str) -> Result<(), BoxFabError> {
    let trimmed = raw.trim();
    let Some((y, m)) = trimmed.split_once('-') else {
        return Err(BoxFabError::InvalidArgument(format!(
            "invalid `--month` `{raw}`: expected YYYY-MM (e.g. 2027-01)"
        )));
    };
    let valid_year = y.len() == 4
        && y.bytes().all(|b| b.is_ascii_digit())
        && y.parse::<u32>().is_ok_and(|yr| (1970..=9999).contains(&yr));
    let valid_month = m.len() == 2
        && m.bytes().all(|b| b.is_ascii_digit())
        && m.parse::<u32>().is_ok_and(|mo| (1..=12).contains(&mo));
    if !valid_year || !valid_month {
        return Err(BoxFabError::InvalidArgument(format!(
            "invalid `--month` `{raw}`: expected YYYY-MM (e.g. 2027-01)"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_year_month() {
        assert!(validate_year_month("2027-01").is_ok());
        assert!(validate_year_month("2026-12").is_ok());
        assert!(validate_year_month("2027-13").is_err());
        assert!(validate_year_month("2027-00").is_err());
        assert!(validate_year_month("27-01").is_err());
    }
}
