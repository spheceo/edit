// A channel grant still says how the channel is shown on every installed Edit.
// An own.<key>.<type> restriction only narrows that grant. Without a matching
// channel it gives no access, and without restrictions all its work is shared.
export const PROJECT_TYPES = ["idea", "thumbnail", "script", "edit"] as const;
export type ProjectType = (typeof PROJECT_TYPES)[number];

const CHANNEL = /^channel\.([a-z0-9][a-z0-9-]{0,39})(\.label)?$/;
const OWN = /^own\.([a-z0-9][a-z0-9-]{0,39})\.([a-z]+)$/;

export function channelGrant(feature: string) {
  const channel = CHANNEL.exec(feature);
  if (channel) return { key: channel[1]!, label: channel[2] !== undefined, own: null };
  const match = OWN.exec(feature);
  const own = match && PROJECT_TYPES.find((type) => type === match[2]);
  return match && own ? { key: match[1]!, label: false, own } : null;
}

/** Keep one grant per channel (the label wins) and each of its restrictions once. */
export function channelChoices(features: string[]) {
  const labels = new Map<string, boolean>();
  const own = new Map<string, Set<string>>();
  for (const feature of features) {
    const grant = channelGrant(feature);
    if (!grant) continue;
    if (grant.own) {
      const limited = own.get(grant.key) ?? new Set<string>();
      limited.add(feature);
      own.set(grant.key, limited);
    } else {
      labels.set(grant.key, grant.label || labels.get(grant.key) === true);
    }
  }
  return [...labels].map(([key, label]) => ({
    key,
    features: [`channel.${key}${label ? ".label" : ""}`, ...(own.get(key) ?? [])],
  }));
}

export function oneGrantPerChannel(perms: string[]) {
  const channels = new Set(perms.filter((perm) => perm.startsWith("edit:") && channelGrant(perm.slice(5))));
  const kept = channelChoices([...channels].map((perm) => perm.slice(5)));
  return [...perms.filter((perm) => !channels.has(perm)), ...kept.flatMap(({ features }) => features.map((feature) => `edit:${feature}`))];
}
