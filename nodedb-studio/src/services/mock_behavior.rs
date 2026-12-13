//! Drives which result every mock seam method returns, so all four async
//! states are reachable on every screen rather than only on CDC.

use std::time::Duration;

use crate::services::error::StudioError;

/// Every mock answer arrives after the caller has drawn once, as a server's
/// does. Without this, code that uses a value before it is there passes
/// every test.
pub async fn late() {
    tokio::task::yield_now().await;
}

/// Which result the mock produces. `Delayed` exists so tests can observe the
/// Loading state and catch guards held across an await.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MockBehavior {
    #[default]
    Ready,
    Empty,
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "only tests build it, through MockConnectionService::erroring"
        )
    )]
    Erroring,
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "only tests build it, through MockConnectionService::delayed"
        )
    )]
    Delayed(Duration),
}

/// Apply the behaviour to a fixture thunk. Every mock seam method is a
/// one-liner over this, which is what keeps the four states uniform.
pub async fn apply<T>(
    behavior: MockBehavior,
    ready: impl FnOnce() -> Vec<T>,
) -> Result<Vec<T>, StudioError> {
    late().await;
    match behavior {
        MockBehavior::Ready => Ok(ready()),
        MockBehavior::Empty => Ok(Vec::new()),
        MockBehavior::Erroring => Err(StudioError::from(
            nodedb_client::NodeDbError::node_unreachable("mock"),
        )),
        MockBehavior::Delayed(d) => {
            tokio::time::sleep(d).await;
            Ok(ready())
        }
    }
}

/// Apply the behaviour to a single-value fixture thunk (used by seam methods
/// that read one value with no "empty" shape at all — `session_info`,
/// `nav_badges`, `record_detail`, `explain`). `Ready` and `Empty` both call
/// the thunk: a fetched single value here is never "empty", it either
/// arrived or it errored, so `Empty` folds into `Ready` rather than
/// inventing an absent value.
pub async fn apply_one<T>(
    behavior: MockBehavior,
    ready: impl FnOnce() -> T,
) -> Result<T, StudioError> {
    late().await;
    match behavior {
        MockBehavior::Ready | MockBehavior::Empty => Ok(ready()),
        MockBehavior::Erroring => Err(StudioError::from(
            nodedb_client::NodeDbError::node_unreachable("mock"),
        )),
        MockBehavior::Delayed(d) => {
            tokio::time::sleep(d).await;
            Ok(ready())
        }
    }
}

/// Apply the behaviour to a single-value fixture thunk whose value can
/// itself be "empty" (used by `run_query`: a zero-row result set is a real,
/// common outcome, not an absent value).
/// Unlike `apply_one`, `Empty` calls `empty` rather than `ready`, so the
/// caller controls exactly what the empty shape looks like.
pub async fn apply_one_or_empty<T>(
    behavior: MockBehavior,
    ready: impl FnOnce() -> T,
    empty: impl FnOnce() -> T,
) -> Result<T, StudioError> {
    late().await;
    match behavior {
        MockBehavior::Ready => Ok(ready()),
        MockBehavior::Empty => Ok(empty()),
        MockBehavior::Erroring => Err(StudioError::from(
            nodedb_client::NodeDbError::node_unreachable("mock"),
        )),
        MockBehavior::Delayed(d) => {
            tokio::time::sleep(d).await;
            Ok(ready())
        }
    }
}

/// Like `apply`, for a fixture read that can itself fail (an unknown id).
/// `Empty` keeps the failure and empties a success.
pub async fn apply_result<T>(
    behavior: MockBehavior,
    ready: Result<Vec<T>, StudioError>,
) -> Result<Vec<T>, StudioError> {
    late().await;
    match behavior {
        MockBehavior::Ready => ready,
        MockBehavior::Empty => ready.map(|_| Vec::new()),
        MockBehavior::Erroring => Err(unreachable_server()),
        MockBehavior::Delayed(d) => {
            tokio::time::sleep(d).await;
            ready
        }
    }
}

/// Like `apply_one`, for a single-value read that can itself fail.
pub async fn apply_one_result<T>(
    behavior: MockBehavior,
    ready: Result<T, StudioError>,
) -> Result<T, StudioError> {
    late().await;
    match behavior {
        MockBehavior::Ready | MockBehavior::Empty => ready,
        MockBehavior::Erroring => Err(unreachable_server()),
        MockBehavior::Delayed(d) => {
            tokio::time::sleep(d).await;
            ready
        }
    }
}

/// A write. `Erroring` refuses it before it touches state, so a failed save
/// leaves the store as it was. `Empty` has no meaning for a write.
pub async fn apply_write<T>(
    behavior: MockBehavior,
    write: impl FnOnce() -> Result<T, StudioError>,
) -> Result<T, StudioError> {
    late().await;
    match behavior {
        MockBehavior::Ready | MockBehavior::Empty => write(),
        MockBehavior::Erroring => Err(unreachable_server()),
        MockBehavior::Delayed(d) => {
            tokio::time::sleep(d).await;
            write()
        }
    }
}

fn unreachable_server() -> StudioError {
    StudioError::from(nodedb_client::NodeDbError::node_unreachable("mock"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ready_returns_the_fixture() {
        let out = apply(MockBehavior::Ready, || vec![1u8, 2]).await;
        assert_eq!(out.expect("ready yields data"), vec![1u8, 2]);
    }

    #[tokio::test]
    async fn empty_returns_no_rows() {
        let out = apply(MockBehavior::Empty, || vec![1u8, 2]).await;
        assert!(out.expect("empty yields Ok").is_empty());
    }

    #[tokio::test]
    async fn erroring_returns_a_retriable_error() {
        let out = apply(MockBehavior::Erroring, || vec![1u8]).await;
        let err = out.expect_err("erroring yields Err");
        assert!(
            err.is_retriable(),
            "demo error must exercise the retry path"
        );
    }

    #[tokio::test]
    async fn delayed_still_returns_the_fixture() {
        let out = apply(MockBehavior::Delayed(Duration::from_millis(5)), || {
            vec![9u8]
        })
        .await;
        assert_eq!(out.expect("delayed yields data"), vec![9u8]);
    }

    #[tokio::test]
    async fn apply_one_ready_returns_the_fixture() {
        let out = apply_one(MockBehavior::Ready, || 7u8).await;
        assert_eq!(out.expect("ready yields data"), 7u8);
    }

    #[tokio::test]
    async fn apply_one_empty_still_returns_the_fixture() {
        // Unlike `apply`, a single value has no "empty" shape: `Empty` folds
        // into `Ready` rather than inventing an absent value.
        let out = apply_one(MockBehavior::Empty, || 7u8).await;
        assert_eq!(out.expect("empty folds into ready"), 7u8);
    }

    #[tokio::test]
    async fn apply_one_erroring_returns_a_retriable_error() {
        let out = apply_one(MockBehavior::Erroring, || 7u8).await;
        let err = out.expect_err("erroring yields Err");
        assert!(
            err.is_retriable(),
            "demo error must exercise the retry path"
        );
    }

    #[tokio::test]
    async fn apply_one_delayed_still_returns_the_fixture() {
        let out = apply_one(MockBehavior::Delayed(Duration::from_millis(5)), || 9u8).await;
        assert_eq!(out.expect("delayed yields data"), 9u8);
    }

    #[tokio::test]
    async fn apply_one_or_empty_ready_returns_the_fixture() {
        let out = apply_one_or_empty(MockBehavior::Ready, || 7u8, || 0u8).await;
        assert_eq!(out.expect("ready yields data"), 7u8);
    }

    #[tokio::test]
    async fn apply_one_or_empty_empty_returns_the_empty_thunk() {
        // Unlike `apply_one`, `Empty` does NOT fold into `Ready` here: the
        // caller's `empty` thunk runs instead, so a genuinely empty payload
        // is reachable for single-value reads that have a real empty shape.
        let out = apply_one_or_empty(MockBehavior::Empty, || 7u8, || 0u8).await;
        assert_eq!(out.expect("empty yields the empty thunk"), 0u8);
    }

    #[tokio::test]
    async fn apply_one_or_empty_erroring_returns_a_retriable_error() {
        let out = apply_one_or_empty(MockBehavior::Erroring, || 7u8, || 0u8).await;
        let err = out.expect_err("erroring yields Err");
        assert!(
            err.is_retriable(),
            "demo error must exercise the retry path"
        );
    }

    #[tokio::test]
    async fn apply_one_or_empty_delayed_still_returns_the_fixture() {
        let out = apply_one_or_empty(
            MockBehavior::Delayed(Duration::from_millis(5)),
            || 9u8,
            || 0u8,
        )
        .await;
        assert_eq!(out.expect("delayed yields data"), 9u8);
    }

    #[tokio::test]
    async fn apply_result_keeps_a_failure_and_empties_a_success() {
        let ok = || Ok(vec![1u8]);
        let bad = || Err::<Vec<u8>, _>(StudioError::NotConnected);
        assert_eq!(
            apply_result(MockBehavior::Ready, ok()).await.expect("ok"),
            vec![1u8]
        );
        assert!(
            apply_result(MockBehavior::Empty, ok())
                .await
                .expect("ok")
                .is_empty()
        );
        assert!(apply_result(MockBehavior::Empty, bad()).await.is_err());
        assert!(apply_result(MockBehavior::Erroring, ok()).await.is_err());
    }

    #[tokio::test]
    async fn apply_write_runs_unless_erroring() {
        let ran = std::cell::Cell::new(false);
        let write = || {
            ran.set(true);
            Ok(1u8)
        };
        assert!(apply_write(MockBehavior::Erroring, write).await.is_err());
        assert!(!ran.get(), "a refused write must not run");
        assert_eq!(
            apply_write(MockBehavior::Empty, || Ok(2u8))
                .await
                .expect("runs"),
            2
        );
    }
}
