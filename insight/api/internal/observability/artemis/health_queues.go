package artemis

import (
	"fmt"
	"math"
	"regexp"
	"time"
)

const (
	// A backlog is a problem once a message sent now waits this many seconds
	// at the present rate, and more arrives than is read.
	healthQueueWaitWarn, healthQueueWaitCritical = 300.0, 1800.0
	// Rates are 5-minute averages: closer than this is the same rate.
	healthQueueSteady = 1.05
	// Fewer waiting messages than this say nothing about a stuck reader.
	healthQueueStuckMin = 100.0
)

// parkedQueue matches the queues that hold messages without a reader by
// design: dead letters, and the delay or retry queues that expire back into
// the real one.
// Written so that both Go and PromQL take it.
const parkedQueueNames = `(^|.*[._:/-])(dlq|dlx|dead|dead[._-]?letters?|errors?|failed|poison|parking([._-]?lot)?|parked|retry|retries|delay|delayed|wait)([._:/-].*|[0-9].*|$)`

var parkedQueue = regexp.MustCompile(`(?i)^(?:` + parkedQueueNames + `)$`)

// The queue monitors name a RabbitMQ queue and a Kafka group on a topic the
// same way Home does: "mail", "shop/mail" (another vhost), "stock on orders".
func rabbitNamed(expr string) string {
	return fmt.Sprintf(`label_replace(label_join(%s, "queue", "/", "vhost", "queue"), "queue", "$1", "queue", "//?(.+)")`, expr)
}

func kafkaNamed(expr string) string {
	return fmt.Sprintf(`label_join(%s, "queue", " on ", "consumergroup", "topic")`, expr)
}

const (
	rabbitBy = "mq_instance, vhost, queue"
	kafkaBy  = "mq_instance, consumergroup, topic"
)

// rabbitRate is a per-queue counter's rate. Counters carry queue_vhost
// instead of vhost; relabelled so they join the gauges.
func rabbitRate(w Workspace, metric string, window time.Duration) string {
	return fmt.Sprintf(`sum by (%s) (label_replace(%s, "vhost", "$1", "queue_vhost", "(.+)"))`, rabbitBy, rateExpr(metric, integrationSelector(w), window))
}

// rabbitDelivered counts deliveries a consumer acknowledges and auto-ack ones.
func rabbitDelivered(w Workspace, window time.Duration) string {
	return fmt.Sprintf("(%s) + (%s)", rabbitRate(w, "rabbitmq_queue_messages_delivered_total", window), rabbitRate(w, "rabbitmq_queue_messages_delivered_ack_total", window))
}

// queueWait is the seconds a message sent now waits: what waits over what is
// read. A queue nobody reads has no such number; queueUnread watches it.
func queueWait(w Workspace) string {
	sel := integrationSelector(w)
	return rabbitNamed(fmt.Sprintf("sum by (%s) (rabbitmq_queue_messages_ready%s) / ((%s) > 0)", rabbitBy, sel, rabbitDelivered(w, monitorWindow))) + " or " +
		kafkaNamed(fmt.Sprintf("sum by (%s) (kafka_consumergroup_lag%s) / (sum by (%s) (%s) > 0)", kafkaBy, sel, kafkaBy, rateExpr("kafka_consumergroup_current_offset", sel, monitorWindow)))
}

// queueUnread is the messages waiting where more arrive and no consumer is
// connected; queues parked by design are left out.
func queueUnread(w Workspace) string {
	sel := integrationSelector(w)
	named := integrationSelector(w, "queue!~"+quote("(?i)"+parkedQueueNames))
	return rabbitNamed(fmt.Sprintf("sum by (%s) (rabbitmq_queue_messages_ready%s) and on (%s) (sum by (%s) (rabbitmq_queue_consumers%s) == 0) and on (%s) (%s > 0)",
		rabbitBy, named, rabbitBy, rabbitBy, sel, rabbitBy, rabbitRate(w, "rabbitmq_queue_messages_published_total", monitorWindow))) + " or " +
		kafkaNamed(fmt.Sprintf("sum by (%s) (kafka_consumergroup_lag%s) and on (mq_instance, consumergroup) (max by (mq_instance, consumergroup) (kafka_consumergroup_members%s) == 0) and on (mq_instance, topic) (sum by (mq_instance, topic) (%s) > 0)",
			kafkaBy, sel, sel, rateExpr("kafka_topic_partition_current_offset", sel, monitorWindow)))
}

func positive(v *float64) bool { return v != nil && *v > 0 }

// queues are Home's queue rows: a queue nobody reads while messages arrive,
// one whose readers take nothing, and a backlog that keeps growing. A number
// that is not known judges nothing.
func (b *healthBuilder) queues() (checked, found int) {
	judge := func(name, where, waiting, nobody string, backlog, readers, in, out *float64, unread string) {
		checked++
		add := func(severity, title, detail, reason string, value *float64) {
			found++
			b.add(HealthEntity{Kind: "queue", Name: name}, HealthSignal{Source: "queue", Severity: severity, Title: title, Detail: detail, Reason: reason, Value: value, View: "queues"})
		}
		if !positive(backlog) || !positive(in) {
			return
		}
		switch {
		case readers != nil && *readers == 0:
			add(unread, nobody, fmt.Sprintf("%.0f messages %s on %s and nothing reads them, while %s/s keep arriving", *backlog, waiting, where, trimFloat(*in)), "queue_unread", backlog)
		case out == nil:
		case *out <= 0:
			if *backlog >= healthQueueStuckMin {
				add(HealthWarning, "Consumers read nothing", fmt.Sprintf("%.0f messages %s on %s; consumers are connected but took none in 5 minutes, while %s/s keep arriving", *backlog, waiting, where, trimFloat(*in)), "queue_stuck", backlog)
			}
		case *in > *out*healthQueueSteady:
			wait := *backlog / *out
			if wait < healthQueueWaitWarn {
				return
			}
			severity := HealthWarning
			if wait >= healthQueueWaitCritical {
				severity = HealthCritical
			}
			minutes := math.Floor(wait / 60)
			add(severity, fmt.Sprintf("Falling behind: a new message waits %.0f minutes", minutes),
				fmt.Sprintf("%.0f messages %s on %s; %s/s arrive and %s/s are read, so the backlog keeps growing", *backlog, waiting, where, trimFloat(*in), trimFloat(*out)), "queue_behind", &wait)
		}
	}
	for _, q := range b.in.Queues.RabbitMQ {
		if parkedQueue.MatchString(q.Queue) {
			checked++
			continue
		}
		name := q.Queue
		if q.VHost != "" && q.VHost != "/" {
			name = q.VHost + "/" + q.Queue
		}
		judge(name, q.Instance, "wait", "No consumer reads this queue", q.Ready, q.Consumers, q.PublishPS, q.DeliverPS, HealthCritical)
	}
	for _, g := range b.in.Queues.Kafka {
		// A group without members may be one nobody uses any more: Kafka keeps
		// its offsets for days. So it warns and no more.
		judge(g.Group+" on "+g.Topic, g.Instance, "are unread", "No member reads this topic", g.Lag, g.Members, g.ProducePS, g.ConsumePS, HealthWarning)
	}
	return checked, found
}
