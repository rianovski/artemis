// Each service's language, as the Service Directory reads it from traces.
// The overview is cached on the server; this reads it once per workspace.
import { useMemo } from "react";
import type { ObservabilityApi, ObsOverview, ObsWorkspace } from "../api/observability.ts";
import { usePageData } from "./observabilityShared.tsx";

export function useServiceLanguages(api: ObservabilityApi, workspace: ObsWorkspace): ReadonlyMap<string, string> {
  const { data } = usePageData<ObsOverview>(() => api.overview(workspace.cluster, workspace.project, "1h"), [api, workspace.cluster, workspace.project]);
  return useMemo(() => {
    const out = new Map<string, string>();
    for (const row of data?.services ?? []) if (row.language) out.set(row.group || row.name, row.language).set(row.name, row.language);
    return out;
  }, [data]);
}
