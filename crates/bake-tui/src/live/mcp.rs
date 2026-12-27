//! MCP diagnostics follow the registry's current state, independently of
//! model turns. The driver owns the subscription and stops reading it
//! before shutting down or replacing the session.

use bake_coding_agent::mcp::{McpServerState, McpServerStatus, McpServers, OAUTH_DEFERRED};
use bake_tui_view::transcript::Row;
use tokio::sync::watch;

#[derive(Debug, Clone, PartialEq, Eq)]
struct NonDeclarableSnapshot {
    name: String,
    generation: u64,
    tools: Vec<String>,
}

pub(super) struct McpNotices {
    servers: McpServers,
    changes: Option<watch::Receiver<u64>>,
    previous: Vec<McpServerStatus>,
    previous_non_declarable: Vec<NonDeclarableSnapshot>,
}

impl McpNotices {
    pub(super) fn new(servers: &McpServers) -> Self {
        Self {
            servers: servers.clone(),
            changes: Some(servers.subscribe()),
            previous: Vec::new(),
            previous_non_declarable: Vec::new(),
        }
    }

    pub(super) async fn changed(&mut self) {
        match &mut self.changes {
            Some(changes) => {
                if changes.changed().await.is_err() {
                    self.changes = None;
                }
            }
            None => std::future::pending().await,
        }
    }

    pub(super) fn take_rows(&mut self, codemode_active: bool) -> Vec<Row> {
        if let Some(changes) = &mut self.changes {
            changes.borrow_and_update();
        }
        let current = self.servers.statuses();
        let current_non_declarable =
            non_declarable_snapshots(&current, &self.servers.non_declarable_tools());
        let mut rows = changed_rows(&self.previous, &current);
        rows.extend(changed_non_declarable_rows(
            &self.previous_non_declarable,
            &current_non_declarable,
            codemode_active,
        ));
        self.previous = current;
        self.previous_non_declarable = current_non_declarable;
        rows
    }
}

fn non_declarable_snapshots(
    statuses: &[McpServerStatus],
    non_declarable: &[(String, Vec<String>)],
) -> Vec<NonDeclarableSnapshot> {
    non_declarable
        .iter()
        .filter(|(_, tools)| !tools.is_empty())
        .filter_map(|(name, tools)| {
            let generation = statuses.iter().find_map(|status| match &status.state {
                McpServerState::Connected { generation, .. } if status.name == *name => {
                    Some(*generation)
                }
                _ => None,
            })?;
            Some(NonDeclarableSnapshot {
                name: name.clone(),
                generation,
                tools: tools.clone(),
            })
        })
        .collect()
}

fn changed_non_declarable_rows(
    previous: &[NonDeclarableSnapshot],
    current: &[NonDeclarableSnapshot],
    codemode_active: bool,
) -> Vec<Row> {
    current
        .iter()
        .filter(|entry| !entry.tools.is_empty() && !previous.contains(entry))
        .map(|entry| {
            let name = super::visible(&entry.name);
            let tools = entry
                .tools
                .iter()
                .map(|tool| super::visible(tool))
                .collect::<Vec<_>>()
                .join(", ");
            let routing = if codemode_active {
                "reached through codemode instead of direct calls"
            } else {
                "omitted while codemode is off"
            };
            Row::Info(format!(
                "MCP server \"{name}\" has tools with non-declarable schemas ({tools}); {routing}."
            ))
        })
        .collect()
}

fn changed_rows(previous: &[McpServerStatus], current: &[McpServerStatus]) -> Vec<Row> {
    current
        .iter()
        .filter(|status| !previous.contains(status))
        .filter_map(|status| {
            // Server errors can contain stderr, credentials, and terminal
            // controls. Only the configured name reaches this diagnostic.
            let name = super::visible(&status.name);
            let mut message = match &status.state {
                McpServerState::Refused { .. } => {
                    format!("MCP server \"{name}\" was refused; its tools are unavailable.")
                }
                McpServerState::Failed { .. } => {
                    format!("MCP server \"{name}\" failed to start; its tools are unavailable.")
                }
                McpServerState::Disconnected { .. } => {
                    format!("MCP server \"{name}\" disconnected; its tools are unavailable.")
                }
                McpServerState::Connected {
                    refresh_error: Some(_),
                    ..
                } => format!(
                    "MCP server \"{name}\" could not refresh its tools; using its previous tool list."
                ),
                _ => return None,
            };
            // A server that requires authorization ends with the OAuth
            // deferral, Bake's own text, so it is shown as well.
            if let McpServerState::Failed { error } | McpServerState::Disconnected { error } =
                &status.state
                && error.ends_with(OAUTH_DEFERRED)
            {
                message.push(' ');
                message.push_str(OAUTH_DEFERRED);
                message.push('.');
            }
            Some(Row::Error(message))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(state: McpServerState) -> Vec<McpServerStatus> {
        vec![McpServerStatus {
            name: "fixture".into(),
            state,
        }]
    }

    #[test]
    fn initial_and_distinct_failures_are_visible_but_repeated_snapshots_are_quiet() {
        let failed = snapshot(McpServerState::Failed {
            error: "first".into(),
        });
        assert_eq!(changed_rows(&[], &failed).len(), 1);
        assert!(changed_rows(&failed, &failed).is_empty());
        let distinct = snapshot(McpServerState::Failed {
            error: "second".into(),
        });
        assert_eq!(changed_rows(&failed, &distinct).len(), 1);
        let connecting = snapshot(McpServerState::Connecting);
        assert!(changed_rows(&failed, &connecting).is_empty());
        assert_eq!(changed_rows(&connecting, &failed).len(), 1);
        let refused = snapshot(McpServerState::Refused {
            reason: "private reason".into(),
        });
        assert_eq!(changed_rows(&[], &refused).len(), 1);
    }

    #[test]
    fn a_new_generation_can_report_the_same_refresh_failure() {
        let failed = |generation| {
            snapshot(McpServerState::Connected {
                tools: 1,
                generation,
                refresh_error: Some("same error".into()),
            })
        };
        assert!(changed_rows(&failed(1), &failed(1)).is_empty());
        assert_eq!(changed_rows(&failed(1), &failed(2)).len(), 1);
    }

    #[test]
    fn server_output_is_omitted_and_names_cannot_control_the_terminal() {
        let status = McpServerStatus {
            name: "host\u{1b}[2J\n\u{202e}name".into(),
            state: McpServerState::Failed {
                error: "SYNTHETIC_SECRET\u{1b}[2J".into(),
            },
        };
        assert_eq!(
            changed_rows(&[], &[status]),
            [Row::Error(
                "MCP server \"host\\u{1b}[2J\\u{a}\\u{202e}name\" failed to start; its tools are unavailable."
                    .into()
            )]
        );
    }

    // A server that requires authorization says that OAuth is
    // deferred, whether it never served or its connection ended; the rest
    // of its error, which a server can shape, stays out.
    #[test]
    fn a_server_that_needs_oauth_shows_the_deferral() {
        let error =
            format!("MCP server \"fixture\" requires authorization (HTTP 401); {OAUTH_DEFERRED}");
        let sentence = format!(" its tools are unavailable. {OAUTH_DEFERRED}.");
        for (state, opening) in [
            (
                McpServerState::Failed {
                    error: error.clone(),
                },
                "MCP server \"fixture\" failed to start;",
            ),
            (
                McpServerState::Disconnected { error },
                "MCP server \"fixture\" disconnected;",
            ),
        ] {
            assert_eq!(
                changed_rows(&[], &snapshot(state)),
                [Row::Error(format!("{opening}{sentence}"))]
            );
        }
        // Another failure says nothing of OAuth.
        let failed = snapshot(McpServerState::Failed {
            error: "spawn failed".into(),
        });
        assert_eq!(
            changed_rows(&[], &failed),
            [Row::Error(
                "MCP server \"fixture\" failed to start; its tools are unavailable.".into()
            )]
        );
    }

    #[test]
    fn ordinary_transitions_and_shutdown_are_quiet() {
        for state in [
            McpServerState::Disabled,
            McpServerState::Connecting,
            McpServerState::Connected {
                tools: 1,
                generation: 1,
                refresh_error: None,
            },
            McpServerState::Stopping { retrying: false },
            McpServerState::Stopping { retrying: true },
            McpServerState::Closed,
        ] {
            assert!(changed_rows(&[], &snapshot(state)).is_empty());
        }
    }

    #[test]
    fn non_declarable_tools_emit_once_per_generation_and_respect_codemode_state() {
        let gen1 = non_declarable_snapshots(
            &snapshot(McpServerState::Connected {
                tools: 2,
                generation: 1,
                refresh_error: None,
            }),
            &[("fixture".into(), vec!["$vectorSearch".into(), "agg".into()])],
        );
        assert_eq!(
            changed_non_declarable_rows(&[], &gen1, true),
            [Row::Info(
                "MCP server \"fixture\" has tools with non-declarable schemas ($vectorSearch, agg); reached through codemode instead of direct calls."
                    .into()
            )]
        );
        // Repeated snapshot for the same generation is quiet.
        assert!(changed_non_declarable_rows(&gen1, &gen1, true).is_empty());

        // Refresh failure on the same generation does not re-emit the notice.
        let gen1_refresh_err = non_declarable_snapshots(
            &snapshot(McpServerState::Connected {
                tools: 2,
                generation: 1,
                refresh_error: Some("failed".into()),
            }),
            &[("fixture".into(), vec!["$vectorSearch".into(), "agg".into()])],
        );
        assert!(changed_non_declarable_rows(&gen1, &gen1_refresh_err, true).is_empty());

        // A new generation re-emits the notice, and reflects codemode off accurately.
        let gen2 = non_declarable_snapshots(
            &snapshot(McpServerState::Connected {
                tools: 2,
                generation: 2,
                refresh_error: None,
            }),
            &[("fixture".into(), vec!["$vectorSearch".into()])],
        );
        assert_eq!(
            changed_non_declarable_rows(&gen1, &gen2, false),
            [Row::Info(
                "MCP server \"fixture\" has tools with non-declarable schemas ($vectorSearch); omitted while codemode is off."
                    .into()
            )]
        );

        // Disconnected servers are excluded from non-declarable snapshots.
        let disconnected = non_declarable_snapshots(
            &snapshot(McpServerState::Disconnected {
                error: "gone".into(),
            }),
            &[("fixture".into(), vec!["$vectorSearch".into()])],
        );
        assert!(disconnected.is_empty());
    }

    #[test]
    fn non_declarable_notice_sanitizes_control_and_bidi_characters() {
        let current = vec![NonDeclarableSnapshot {
            name: "srv\u{1b}[31m\n\u{202e}".into(),
            generation: 1,
            tools: vec!["bad\u{07}\rtool".into()],
        }];
        assert_eq!(
            changed_non_declarable_rows(&[], &current, true),
            [Row::Info(
                "MCP server \"srv\\u{1b}[31m\\u{a}\\u{202e}\" has tools with non-declarable schemas (bad\\u{7}\\u{d}tool); reached through codemode instead of direct calls."
                    .into()
            )]
        );
    }
}
