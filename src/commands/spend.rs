//! `maestro spend [filter] [--days N] [--vs-budget]` — what a pod actually spends:
//! its money OUT, which the API reports through two functions — card transactions
//! (debit) and outgoing transfers (ACH). Inter-pod moves don't count; that's money
//! staying in your pods, not spend. Read-only. `--vs-budget` compares real monthly
//! spend to the pod's declared amount (from its name).

use colored::Colorize;
use jiff::{Timestamp, ToSpan};
use sequence_rs::Sequence;
use sequence_rs::model::account::{AccountSummary, AccountType};
use sequence_rs::model::transaction::{CardTransactionSubtype, Transaction};
use sequence_rs::model::transfer::{Transfer, TransferDirection, TransferStatus};

use crate::cards::{
    ach_outflow_cents, declared_monthly_cents, is_spend, monthly_run_rate_cents,
    native_from_monthly_cents, net_spend_cents, round_up_to_dollar,
};
use crate::derive::{self, Frequency};
use crate::fetch;
use crate::money::dollars;
use crate::state::Onboarding;

/// One outflow row, normalized across card + ACH for display.
struct Entry {
    date: jiff::civil::Date,
    /// Positive = money out; negative = a card refund.
    cents: i64,
    label: String,
    channel: &'static str,
    /// Only `Complete` rows count toward the totals; others are shown but flagged.
    status: TransferStatus,
}

/// A pod's spend over the window, split by channel.
struct PodSpend<'a> {
    pod: &'a AccountSummary,
    card_cents: i64,
    ach_cents: i64,
    entries: Vec<Entry>,
}

impl PodSpend<'_> {
    fn total(&self) -> i64 {
        self.card_cents + self.ach_cents
    }
}

pub async fn run(
    onboarding: &Onboarding,
    client: &Sequence,
    filter: Option<&str>,
    days: u32,
    vs_budget: bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let accounts = fetch::accounts(client).await?;
    let needle = filter.unwrap_or("").to_lowercase();
    let pods: Vec<&AccountSummary> = accounts
        .iter()
        .filter(|a| a.account_type == AccountType::Pod && a.name.to_lowercase().contains(&needle))
        .collect();

    // Both spend channels in the window, fanned out per pod (concurrent). A pod we
    // can't read fails the report: shown as "no spend" it would read as truth.
    let from = Timestamp::now() - (i64::from(days) * 24).hours();
    let fetched = futures::future::try_join_all(pods.iter().map(|a| async move {
        let read = async {
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>((
                fetch::card_transactions_since(client, &a.id, from).await?,
                fetch::outgoing_transfers_since(client, &a.id, from).await?,
            ))
        };
        read.await
            .map_err(|e| format!("could not read spend for {}: {e}", a.name))
    }))
    .await?;

    let mut spends: Vec<PodSpend> = pods
        .into_iter()
        .zip(fetched)
        .map(|(pod, (card, ach))| build(pod, card, ach))
        .filter(|s| !s.entries.is_empty())
        .collect();

    if spends.is_empty() {
        println!("no spend in the last {days}d for the matched pods.");
        return Ok(());
    }
    spends.sort_by_key(|s| std::cmp::Reverse(s.total())); // biggest spenders first

    if vs_budget {
        report_vs_budget(onboarding, &spends, days);
    } else {
        report_spend(&spends, days);
    }
    Ok(())
}

/// Combine a pod's card + ACH rows into one channel-tagged spend picture.
fn build(pod: &AccountSummary, card: Vec<Transaction>, ach: Vec<Transfer>) -> PodSpend<'_> {
    let card_cents = net_spend_cents(&card);
    let ach_cents = ach_outflow_cents(&ach);
    let mut entries = Vec::new();
    for t in card.iter().filter(|t| is_spend(t)) {
        let refund = matches!(t.subtype, CardTransactionSubtype::Refund);
        let label = t.description.split(" | ").next().unwrap_or(&t.description);
        entries.push(Entry {
            date: crate::dates::local_date(t.created_at),
            cents: if refund {
                -t.amount_in_cents
            } else {
                t.amount_in_cents
            },
            label: label.to_string(),
            channel: "card",
            status: t.status,
        });
    }
    for t in &ach {
        if t.direction != TransferDirection::MoneyOut {
            continue;
        }
        let dest = t.destination.as_ref().map_or("—", |d| d.name.as_str());
        let label = dest.split(" | ").next().unwrap_or(dest);
        entries.push(Entry {
            date: crate::dates::local_date(t.created_at),
            cents: t.amount_in_cents,
            label: label.to_string(),
            channel: "ACH",
            status: t.status,
        });
    }
    entries.sort_by_key(|e| std::cmp::Reverse(e.date));
    PodSpend {
        pod,
        card_cents,
        ach_cents,
        entries,
    }
}

fn report_spend(spends: &[PodSpend], days: u32) {
    for s in spends {
        let header = format!(
            "=== {}  ·  spend ({days}d): {}   (card {} · ACH {}) ===",
            s.pod.name,
            dollars(s.total()),
            dollars(s.card_cents),
            dollars(s.ach_cents),
        );
        println!("\n{}", header.cyan().bold());
        for e in s.entries.iter().take(15) {
            let amt = format!("{:>9}", dollars(e.cents.abs()));
            let (tag, amt_c) = if e.cents < 0 {
                ("refund".green(), amt.green())
            } else if e.channel == "ACH" {
                ("ACH   ".yellow(), amt.normal())
            } else {
                ("card  ".normal(), amt.normal())
            };
            let st = if e.status == TransferStatus::Complete {
                String::new()
            } else {
                format!("  [{:?} — not counted]", e.status)
                    .red()
                    .to_string()
            };
            println!(
                "  {}  {tag} {amt_c}  {}{st}",
                e.date.to_string().dimmed(),
                e.label
            );
        }
        if s.entries.len() > 15 {
            println!("  … {} more", s.entries.len() - 15);
        }
    }
}

fn report_vs_budget(onboarding: &Onboarding, spends: &[PodSpend], days: u32) {
    // Paydays per month, from the discovered schedule (per-paycheck top-ups need it).
    let (sched, _) = onboarding.pay_schedule();
    let today = crate::dates::today();
    let ppm = sched.paydays_in(today - 30.days(), today).len().max(1) as i64;

    println!(
        "{}\n",
        format!("spend vs. declared budget (monthly, from a {days}d window):").bold()
    );
    for s in spends {
        let actual_m = monthly_run_rate_cents(s.total(), days as i64);
        match derive::derive_bill(&s.pod.name) {
            Some(b) => {
                let (name, amt, freq) = (b.name, b.amount_cents, b.frequency);
                // A `topup` pod's amount is a per-paycheck CAP and a `keep` pod's is
                // a level to refill to — not fixed bills, so spending under them is
                // normal headroom, and "set the amount to X" doesn't apply.
                let is_cap = matches!(freq, Frequency::Paycheck | Frequency::Hold);
                let decl_m = declared_monthly_cents(amt, &freq, ppm);
                let drift = actual_m - decl_m;
                let drift_s = format!("{:>10}", dollars(drift));
                let (drift_c, flag) = if drift.abs() < 500 {
                    (drift_s.green(), String::new())
                } else if drift > 0 {
                    let msg = if is_cap {
                        "  <-- over the cap"
                    } else {
                        "  <-- spends more than budgeted"
                    };
                    (drift_s.red().bold(), msg.red().to_string())
                } else if is_cap {
                    (drift_s.dimmed(), String::new()) // under a cap is benign headroom
                } else {
                    (
                        drift_s.blue(),
                        "  <-- budgeted more than spent".blue().to_string(),
                    )
                };
                let label = if is_cap { "cap     " } else { "budgeted" };
                println!(
                    "  {:<20} {label} {:>10}/mo   actual {:>10}/mo   drift {drift_c}{flag}",
                    name.chars().take(20).collect::<String>(),
                    dollars(decl_m),
                    dollars(actual_m),
                );
                // The "set the amount to X" suggestion fits a real bill, not a cap.
                if !is_cap && drift.abs() >= 500 {
                    let suggest =
                        round_up_to_dollar(native_from_monthly_cents(actual_m, &freq, ppm));
                    println!(
                        "{}",
                        format!(
                            "      → set the pod amount to ~{} (currently {})",
                            dollars(suggest),
                            dollars(amt),
                        )
                        .dimmed()
                    );
                }
            }
            None => println!(
                "{}",
                format!(
                    "  {:<20} actual {:>10}/mo   (not a budgeted bill)",
                    s.pod.name.chars().take(20).collect::<String>(),
                    dollars(actual_m),
                )
                .dimmed()
            ),
        }
    }
    let footer = if days < 90 {
        format!(
            "(card + ACH spend; rates projected from a {days}d window — use `--days 90` for a steadier figure)"
        )
    } else {
        format!("(card + ACH spend; rates projected from a {days}d window)")
    };
    println!("\n{}", footer.dimmed());
}
