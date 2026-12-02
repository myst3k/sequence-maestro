//! One hardened data-access layer over the Sequence API: every maestro read goes
//! through here, so pagination, burst-throttling, retries, and status semantics
//! are decided once. (Four balance fetchers and six transfer fetchers once lived
//! across the commands, each missing a different hard-won lesson.)

use std::collections::HashMap;

use futures::TryStreamExt;
use jiff::Timestamp;
use sequence_rs::model::account::{Account, AccountId, AccountSummary, Balance};
use sequence_rs::model::common::HoldReason;
use sequence_rs::model::rule::Rule;
use sequence_rs::model::transaction::Transaction;
use sequence_rs::model::transfer::{
    CreateTransferRequest, Transfer, TransferDirection, TransferStatus,
};
use sequence_rs::{
    ListAccountTransfersParams, ListAccountsParams, ListCardTransactionsParams, ListRulesParams,
    Sequence,
};

use crate::cards::{ach_outflow_cents, net_spend_cents};

type Error = Box<dyn std::error::Error + Send + Sync>;

/// Milliseconds to stagger per-account detail GETs. Firing ~50 at once stampedes
/// the API — calls fail and used to be read as $0, flip-flopping decisions run to
/// run. A stagger keeps only a handful in flight, so rate limiting + retries hold.
const DETAIL_STAGGER_MS: u64 = 100;

/// A transfer that actually moved money. Everything else — pending, failed,
/// bounced, cancelled — is an intention, not spend or income.
pub fn settled(t: &Transfer) -> bool {
    t.status == TransferStatus::Complete
}

/// Every account, across all pages (never truncates at one page).
pub async fn accounts(client: &Sequence) -> Result<Vec<AccountSummary>, Error> {
    let params = ListAccountsParams::default();
    Ok(client.accounts_stream(&params).try_collect().await?)
}

/// Full details (balance, APR, liability info) for each id, in order. Staggered
/// launch, stragglers retried once serially, and a detail we still can't read is
/// a hard error — acting on a phantom $0 moves real money.
pub async fn account_details(client: &Sequence, ids: &[String]) -> Result<Vec<Account>, Error> {
    let fetched = futures::future::join_all(ids.iter().enumerate().map(|(i, id)| async move {
        tokio::time::sleep(std::time::Duration::from_millis(
            i as u64 * DETAIL_STAGGER_MS,
        ))
        .await;
        client.account(&AccountId::from(id)).await
    }))
    .await;
    let mut out = Vec::with_capacity(ids.len());
    for (id, res) in ids.iter().zip(fetched) {
        match res {
            Ok(a) => out.push(a),
            Err(_) => out.push(
                client
                    .account(&AccountId::from(id))
                    .await
                    .map_err(|e| format!("could not read account {id}: {e}"))?,
            ),
        }
    }
    Ok(out)
}

/// Per-account AVAILABLE balances in cents (held funds aren't spendable). No
/// balance object is $0 (an empty pod); a balance the API couldn't read, or an
/// unreadable account, is a hard error, never a silent $0.
pub async fn balances(client: &Sequence, ids: &[String]) -> Result<HashMap<String, i64>, Error> {
    let details = account_details(client, ids).await?;
    let mut out = HashMap::with_capacity(ids.len());
    for (id, a) in ids.iter().zip(details) {
        out.insert(id.clone(), available_cents(id, a.balance.as_ref())?);
    }
    Ok(out)
}

fn available_cents(id: &str, b: Option<&Balance>) -> Result<i64, Error> {
    let Some(b) = b else { return Ok(0) };
    if let Some(code) = &b.error {
        return Err(format!("balance unavailable for {id}: {code}").into());
    }
    match (b.available_balance_in_cents, b.balance_in_cents) {
        (Some(avail), _) => Ok(avail),
        (None, None) => Ok(0),
        (None, Some(_)) => Err(format!("available balance missing for {id}").into()),
    }
}

/// Every transfer for `account_id` matching `params`, across all pages.
pub async fn transfers(
    client: &Sequence,
    account_id: &str,
    params: ListAccountTransfersParams,
) -> Result<Vec<Transfer>, Error> {
    let id = AccountId::from(account_id);
    Ok(client
        .account_transfers_stream(&id, &params)
        .try_collect()
        .await?)
}

/// One page of the most recent transfers — for display lists.
pub async fn recent_transfers(
    client: &Sequence,
    account_id: &str,
    limit: u32,
) -> Result<Vec<Transfer>, Error> {
    let page = client
        .account_transfers(
            &AccountId::from(account_id),
            &ListAccountTransfersParams {
                page_size: Some(limit),
                ..Default::default()
            },
        )
        .await?;
    Ok(page.items)
}

/// Every card transaction for `pod_id` at/after `from`, across pages.
pub async fn card_transactions_since(
    client: &Sequence,
    pod_id: &str,
    from: Timestamp,
) -> Result<Vec<Transaction>, Error> {
    let id = AccountId::from(pod_id);
    let params = ListCardTransactionsParams {
        from: Some(from),
        ..Default::default()
    };
    Ok(client
        .card_transactions_stream(&id, &params)
        .try_collect()
        .await?)
}

/// Every outgoing (`MONEY_OUT`) transfer for `pod_id` at/after `from`, across
/// pages. Inter-pod `INTERNAL` moves are excluded by the filter — those aren't spend.
pub async fn outgoing_transfers_since(
    client: &Sequence,
    pod_id: &str,
    from: Timestamp,
) -> Result<Vec<Transfer>, Error> {
    transfers(
        client,
        pod_id,
        ListAccountTransfersParams {
            direction: Some(TransferDirection::MoneyOut),
            from: Some(from),
            ..Default::default()
        },
    )
    .await
}

/// Every supported rule with full detail (enabled and disabled), fetched
/// serially: it's a handful of GETs, and a silently dropped rule would read as
/// "that rule doesn't exist".
pub async fn rules_detailed(client: &Sequence) -> Result<Vec<Rule>, Error> {
    let list = client
        .rules(&ListRulesParams {
            page_size: Some(100),
            ..Default::default()
        })
        .await?;
    let mut out = Vec::new();
    for s in list.items.iter().filter(|s| s.is_supported) {
        out.push(
            client
                .rule(&s.id)
                .await
                .map_err(|e| format!("could not read rule {}: {e}", s.id))?,
        );
    }
    Ok(out)
}

/// The ONLY money-moving call in maestro: one transfer, `from` → `to`. The
/// idempotency key is left `None` so the client generates a uuidv7 — a retried
/// request can't double-move money. Anything but an in-flight or settled status
/// is an error, so callers stop before legs that depend on this money.
pub async fn create_transfer(
    client: &Sequence,
    from: &str,
    to: &str,
    amount_cents: i64,
) -> Result<Transfer, Error> {
    let req = CreateTransferRequest::new(from, to, amount_cents);
    let t = client.create_transfer(&req, None).await?;
    submission_ok(&t)?;
    Ok(t)
}

/// Accepted = moving or settled. A hold moved nothing yet.
fn submission_ok(t: &Transfer) -> Result<(), Error> {
    match t.status {
        TransferStatus::Processing | TransferStatus::Pending | TransferStatus::Complete => Ok(()),
        s if s.is_on_hold() => Err(match t.hold_reason {
            Some(HoldReason::AwaitingFunds) => {
                format!("transfer {}: on hold awaiting funds, nothing moved", t.id)
            }
            _ => format!("transfer {}: awaiting approval, nothing moved", t.id),
        }
        .into()),
        status => Err(format!(
            "transfer {}: {status:?}{}",
            t.id,
            t.error_code
                .as_deref()
                .map(|c| format!(" ({c})"))
                .unwrap_or_default()
        )
        .into()),
    }
}

/// Total money OUT of `pod_id` at/after `from`: net card spend + settled ACH.
/// (The summers in `cards` count only COMPLETE rows.)
pub async fn outflow_since_cents(
    client: &Sequence,
    pod_id: &str,
    from: Timestamp,
) -> Result<i64, Error> {
    Ok(
        net_spend_cents(&card_transactions_since(client, pod_id, from).await?)
            + ach_outflow_cents(&outgoing_transfers_since(client, pod_id, from).await?),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(status: TransferStatus) -> Transfer {
        Transfer {
            id: "t-1".into(),
            amount_in_cents: 4_200,
            direction: TransferDirection::Internal,
            status,
            ..Default::default()
        }
    }

    fn bal(avail: Option<i64>, total: Option<i64>, error: Option<&str>) -> Balance {
        Balance {
            balance_in_cents: total,
            available_balance_in_cents: avail,
            error: error.map(String::from),
            ..Default::default()
        }
    }

    #[test]
    fn in_flight_and_settled_transfers_are_accepted() {
        for s in [
            TransferStatus::Processing,
            TransferStatus::Pending,
            TransferStatus::Complete,
        ] {
            assert!(submission_ok(&sent(s)).is_ok(), "{s:?}");
        }
    }

    #[test]
    fn unaccepted_transfers_stop_the_run() {
        for s in [
            TransferStatus::OnHold,
            TransferStatus::ApprovalPending,
            TransferStatus::ApprovalDenied,
            TransferStatus::Error,
            TransferStatus::Incomplete,
            TransferStatus::Cancelled,
            TransferStatus::Unknown,
        ] {
            assert!(submission_ok(&sent(s)).is_err(), "{s:?}");
        }
    }

    #[test]
    fn a_hold_names_its_reason() {
        let mut t = sent(TransferStatus::OnHold);
        t.hold_reason = Some(HoldReason::Approval);
        let msg = submission_ok(&t).unwrap_err().to_string();
        assert!(msg.contains("awaiting approval"), "{msg}");
        t.hold_reason = Some(HoldReason::AwaitingFunds);
        let msg = submission_ok(&t).unwrap_err().to_string();
        assert!(msg.contains("awaiting funds"), "{msg}");
    }

    #[test]
    fn failed_transfer_error_names_the_code() {
        let mut t = sent(TransferStatus::Error);
        t.error_code = Some("INSUFFICIENT_FUNDS".into());
        let msg = submission_ok(&t).unwrap_err().to_string();
        assert!(msg.contains("INSUFFICIENT_FUNDS"), "{msg}");
    }

    #[test]
    fn balance_uses_available_not_total() {
        let b = bal(Some(7_000), Some(10_000), None);
        assert_eq!(available_cents("pod", Some(&b)).unwrap(), 7_000);
    }

    #[test]
    fn balance_error_is_a_hard_error() {
        let b = bal(None, None, Some("BALANCE_UNAVAILABLE"));
        assert!(available_cents("pod", Some(&b)).is_err());
    }

    #[test]
    fn total_without_available_is_a_hard_error() {
        let b = bal(None, Some(10_000), None);
        assert!(available_cents("pod", Some(&b)).is_err());
    }

    #[test]
    fn no_balance_object_is_zero() {
        assert_eq!(available_cents("pod", None).unwrap(), 0);
    }
}
