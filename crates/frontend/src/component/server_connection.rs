//! A quick pre-match check, available from the ping on a saved server row.

use bridge::{
    handle::BackendHandle,
    instance::{ConnectionCheck, InstanceID, InstanceServerSummary, PingAdapter, PingConnection, PreviousPing},
    message::MessageToBackend,
};
use gpui::*;
use gpui_component::{
    Sizable, WindowExt,
    button::{Button, ButtonVariants},
    notification::Notification,
};

pub(super) fn button(
    key: usize,
    id: InstanceID,
    server: &InstanceServerSummary,
    backend: &BackendHandle,
    label: String,
    color: Hsla,
) -> AnyElement {
    let backend = backend.clone();
    let address = server.ip.clone();
    Button::new(("check-server-connection", key))
        .ghost()
        .xsmall()
        .compact()
        .accessibility_label(format!("{} · {label}", t::aurora::check_connection()))
        .tooltip(t::aurora::check_connection())
        .child(div().text_sm().text_color(color).child(label))
        .on_click(move |_, window, cx| {
            let (channel, response) = tokio::sync::oneshot::channel();
            backend.send(MessageToBackend::CheckServerConnection {
                id,
                address: address.clone(),
                channel,
            });
            window.push_notification(Notification::info(t::aurora::checking_connection()).id::<ConnectionCheck>(), cx);
            window
                .spawn(cx, async move |cx| {
                    let result = response.await.unwrap_or(ConnectionCheck::Unavailable);
                    let _ = cx.update(|window, cx| {
                        window.push_notification(notification(result).id::<ConnectionCheck>(), cx);
                    });
                })
                .detach();
        })
        .into_any_element()
}

fn adapter_label(adapter: PingAdapter) -> &'static str {
    match adapter {
        PingAdapter::Ethernet => t::aurora::adapter_ethernet(),
        PingAdapter::Wifi => t::aurora::adapter_wifi(),
    }
}

fn append_traffic(label: &mut String, connection: Option<PingConnection>) {
    use crate::entity::traffic_rate_label;

    if let Some(traffic) = connection.and_then(|connection| connection.traffic) {
        label.push('\n');
        label.push_str(&t::aurora::ping_traffic(
            &traffic_rate_label(traffic.received_mbps),
            &traffic_rate_label(traffic.sent_mbps),
        ));
    }
}

fn previous_label(previous: PreviousPing) -> String {
    let age = previous.age.as_secs();
    let ago = if age < 60 {
        t::aurora::check_seconds_ago(&age.to_string()).to_string()
    } else {
        t::aurora::check_minutes_ago(&(age / 60).to_string()).to_string()
    };
    let mut label = t::aurora::previous_ping(&previous.median.as_millis().to_string(), &ago).to_string();
    if let Some(connection) = previous.connection {
        label.push_str(" · ");
        label.push_str(adapter_label(connection.adapter));
    }
    append_traffic(&mut label, previous.connection);
    label
}

fn notification(result: ConnectionCheck) -> Notification {
    match result {
        ConnectionCheck::Busy => Notification::info(t::aurora::connection_busy()),
        ConnectionCheck::Paused => Notification::info(t::aurora::server_ping_paused()),
        ConnectionCheck::Unavailable => Notification::warning(t::aurora::connection_unavailable()),
        ConnectionCheck::Measured {
            median,
            fastest,
            slowest,
            replies,
            connection,
            previous,
        } => {
            let median = median.as_millis().to_string();
            let result = if replies == 1 {
                Notification::warning(t::aurora::connection_single(&median))
            } else {
                let mut message = t::aurora::connection_result(
                    &median,
                    &fastest.as_millis().to_string(),
                    &slowest.as_millis().to_string(),
                    &replies.to_string(),
                )
                .to_string();
                append_traffic(&mut message, connection);
                if let Some(previous) = previous {
                    message.push('\n');
                    message.push_str(&previous_label(previous));
                }
                Notification::info(message)
            };
            match connection {
                Some(connection) => result.title(t::aurora::ping_adapter(adapter_label(connection.adapter))),
                None => result,
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{PingAdapter, PingConnection, append_traffic};
    use bridge::instance::PingTraffic;

    #[test]
    fn traffic_line_distinguishes_small_transfers_from_zero_and_missing_data() {
        let mut text = "result".to_owned();
        let mut connection = PingConnection {
            adapter: PingAdapter::Wifi,
            traffic: None,
        };
        append_traffic(&mut text, None);
        append_traffic(&mut text, Some(connection));
        assert_eq!(text, "result");
        connection.traffic = Some(PingTraffic {
            received_mbps: 0.005,
            sent_mbps: 0.0,
        });
        append_traffic(&mut text, Some(connection));
        assert!(text.contains("<0.01 Mbps") && text.contains("0.00 Mbps"));
        assert_eq!(text.lines().count(), 2);
    }
}
