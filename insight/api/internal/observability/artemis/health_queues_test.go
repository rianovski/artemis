package artemis

import (
	"strings"
	"testing"
)

func TestHealthQueues(t *testing.T) {
	in := healthInputs()
	in.Queues = &Queues{
		RabbitMQ: []RabbitQueue{
			{Instance: "mq", VHost: "/", Queue: "healthy", Ready: f64(3), Consumers: f64(2), PublishPS: f64(5), DeliverPS: f64(5)},
			{Instance: "mq", VHost: "/", Queue: "unread", Ready: f64(40), Consumers: f64(0), PublishPS: f64(2), DeliverPS: f64(0)},
			{Instance: "mq", VHost: "/", Queue: "idle", Ready: f64(40), Consumers: f64(0), PublishPS: f64(0), DeliverPS: f64(0)},
			{Instance: "mq", VHost: "/", Queue: "orders.dlq", Ready: f64(40), Consumers: f64(0), PublishPS: f64(2), DeliverPS: f64(0)},
			{Instance: "mq", VHost: "shop", Queue: "mail", Ready: f64(1240), Consumers: f64(2), PublishPS: f64(3.2), DeliverPS: f64(2.6)},
			{Instance: "mq", VHost: "/", Queue: "draining", Ready: f64(9000), Consumers: f64(2), PublishPS: f64(3), DeliverPS: f64(6)},
			{Instance: "mq", VHost: "/", Queue: "unknown", Ready: f64(9000), PublishPS: f64(3)},
		},
		Kafka: []KafkaGroup{
			{Instance: "k", Group: "stock", Topic: "orders", Lag: f64(90000), Members: f64(2), ProducePS: f64(60), ConsumePS: f64(40)},
			{Instance: "k", Group: "old", Topic: "orders", Lag: f64(90000), Members: f64(0), ProducePS: f64(60), ConsumePS: f64(0)},
			{Instance: "k", Group: "stuck", Topic: "orders", Lag: f64(500), Members: f64(1), ProducePS: f64(60), ConsumePS: f64(0)},
		},
	}
	h := BuildHealth(in)
	if len(h.Issues) != 5 {
		t.Fatalf("issues = %+v", h.Issues)
	}
	for name, want := range map[string][2]string{
		"unread": {HealthCritical, "queue_unread"}, "shop/mail": {HealthWarning, "queue_behind"},
		"stock on orders": {HealthCritical, "queue_behind"}, "old on orders": {HealthWarning, "queue_unread"}, "stuck on orders": {HealthWarning, "queue_stuck"},
	} {
		s := issueFor(t, h, "queue", name).Signals[0]
		if s.Severity != want[0] || s.Reason != want[1] || s.View != "queues" {
			t.Errorf("%s = %+v", name, s)
		}
	}
	if s := issueFor(t, h, "queue", "shop/mail").Signals[0]; !strings.Contains(s.Title, "7 minutes") || !strings.Contains(s.Detail, "3.2/s arrive and 2.6/s are read") {
		t.Errorf("mail = %+v", s)
	}
	if src := sourceFor(t, h, "queue"); src.Checked != 10 || src.Found != 5 {
		t.Errorf("source = %+v", src)
	}
	// A workspace without queues does not list them as something unread.
	in.Queues = &Queues{}
	for _, s := range BuildHealth(in).Sources {
		if s.Key == "queue" {
			t.Fatalf("no queue, yet a source: %+v", s)
		}
	}
}

func TestParkedQueueNames(t *testing.T) {
	for _, name := range []string{"orders.dlq", "dead-letter", "orders_dlq", "mail.retry", "mail.retry.30", "payments:error", "job-delayed"} {
		if !parkedQueue.MatchString(name) {
			t.Errorf("%s is parked by design", name)
		}
	}
	for _, name := range []string{"orders", "deadline-reminders", "retryable", "waitlist"} {
		if parkedQueue.MatchString(name) {
			t.Errorf("%s is an ordinary queue", name)
		}
	}
}

func TestQueueMonitors(t *testing.T) {
	w := Workspace{Cluster: "c", Project: "p"}
	wait := queueWait(w)
	for _, part := range []string{"rabbitmq_queue_messages_ready", "rabbitmq_queue_messages_delivered_ack_total", "kafka_consumergroup_lag", "kafka_consumergroup_current_offset", `"queue", " on ", "consumergroup", "topic"`} {
		if !strings.Contains(wait, part) {
			t.Errorf("queue_wait without %s: %s", part, wait)
		}
	}
	if unread := queueUnread(w); !strings.Contains(unread, `queue!~"(?i)(^|.*[._:/-])(dlq|`) || !strings.Contains(unread, "kafka_consumergroup_members") {
		t.Errorf("queue_unread = %s", unread)
	}
	// A firing monitor and Home's own row about a queue are one issue.
	b := &healthBuilder{}
	for group, name := range map[string]string{"mq/email.send": "email.send", "mq/shop/mail": "shop/mail", "k/stock on orders": "stock on orders"} {
		if e := b.monitorEntity(MonitorTemplate{GroupedBy: "queue"}, group); e.Kind != "queue" || e.Name != name {
			t.Errorf("%s = %+v", group, e)
		}
	}
}
