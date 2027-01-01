use scomp_storage::{OAuthTokenTtl, Store};

pub(crate) fn issue_oauth_pair(
    store: &Store,
    resource: &str,
    issued_at: i64,
) -> scomp_storage::OAuthTokenPair {
    store
        .oauth_token_issue(
            "client-1",
            resource,
            "mcp",
            OAuthTokenTtl {
                access_secs: 3600,
                refresh_secs: 2_592_000,
            },
            issued_at,
        )
        .unwrap()
}
