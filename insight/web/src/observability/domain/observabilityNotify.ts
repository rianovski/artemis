import type { ObsChannelKind, ObsMonitorChannel, ObsNotifyChannel, ObsNotifyChannelInput } from "../api/observability.ts";

/** Why a Teams chat id cannot be saved, or "" when it can (empty removes the route). */
export function notifyChatProblem(text: string): string {
  const chat = text.trim();
  if (/\s/.test(chat)) return "A chat id has no spaces.";
  if (chat.length > 512) return "A chat id is at most 512 characters.";
  return "";
}

/** Each kind of alert channel: what it is called and what the form asks for. */
export const CHANNEL_KINDS: Record<ObsChannelKind, { label: string; mark: string; secret: string; secretHint: string; target: string; targetHint: string }> = {
  slack: { label: "Slack", mark: "S", secret: "Webhook address", secretHint: "https://hooks.slack.com/services/…", target: "", targetHint: "" },
  email: { label: "Email", mark: "@", secret: "", secretHint: "", target: "Recipients", targetHint: "oncall@example.com, lead@example.com" },
  telegram: { label: "Telegram", mark: "T", secret: "Bot token", secretHint: "From @BotFather, like 123456:ABC…", target: "Chat id", targetHint: "-1001234567890 or @channelname" },
  pagerduty: { label: "PagerDuty", mark: "PD", secret: "Routing key", secretHint: "32 characters, from an Events API v2 integration", target: "Region", targetHint: "" },
  webhook: { label: "Webhook", mark: "{}", secret: "Address", secretHint: "https://…", target: "", targetHint: "" },
};
export const CHANNEL_KIND_LIST = Object.keys(CHANNEL_KINDS) as ObsChannelKind[];

export const emptyChannel = (kind: ObsChannelKind = "slack"): ObsNotifyChannelInput =>
  ({ name: "", kind, target: kind === "pagerduty" ? "us" : "", secret: "", signing_secret: "", teams: [], all_alerts: true, enabled: true });

/** Why a channel cannot be saved yet, or "" when it can. The server checks the rest. */
export function channelProblem(c: ObsNotifyChannelInput, isNew: boolean): string {
  if (!c.name.trim()) return "Give the channel a name.";
  const kind = CHANNEL_KINDS[c.kind];
  if (isNew && kind.secret && !c.secret.trim()) return `${kind.secret} is required.`;
  if (kind.target && !c.target.trim()) return `${kind.target} is required.`;
  if (!c.teams.length) return "Choose at least one team.";
  return "";
}

/** Where a saved channel sends, in words; never its secret. */
export function channelTarget(c: Pick<ObsNotifyChannel, "kind" | "target" | "signed">): string {
  if (c.kind === "pagerduty") return c.target === "eu" ? "EU service region" : "US service region";
  if (c.kind === "webhook") return c.signed ? `${c.target}, signed` : c.target;
  return c.target;
}

/** Where a monitor's alerts go, in words. */
export function monitorDestination(chosen: number[] | undefined, channels: ObsMonitorChannel[]): string {
  const picked = channels.filter((c) => chosen?.includes(c.id));
  const goes = picked.length ? picked : channels.filter((c) => c.all_alerts);
  return goes.length ? goes.map((c) => (c.enabled ? c.name : `${c.name} (off)`)).join(", ") : "Nowhere: no channel gets this workspace's alerts";
}
