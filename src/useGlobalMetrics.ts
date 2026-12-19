import { useEffect, useState } from "react";
import { invoke } from "./transport";
import type { GlobalMetrics } from "./globalMetrics";

// How often the pane asks again while a repository's first copy runs.
const IMPORT_POLL_MS = 30_000;

// The global metrics of `project`, or of every project when it is "", asked again while a first copy runs. An answer
// or failure for a project picked before is dropped. `m` is null until the first answer for this project.
export function useGlobalMetrics(project: string) {
  const [m, setM] = useState<GlobalMetrics | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    let timer: ReturnType<typeof setTimeout>;
    const load = () =>
      invoke<GlobalMetrics>("global_metrics", { project: project || null }).then(
        (r) => {
          if (!live) return;
          setM(r);
          setError(null);
          if (r.importing.length) timer = setTimeout(load, IMPORT_POLL_MS);
        },
        (e) => live && setError(String(e)),
      );
    setM(null);
    load();
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [project]);
  return { m, error };
}
