import { useRef } from "react";
import { latestGate } from "./gate";

/** latestGate 的 hook 版：同一個元件存活期間共用一個閘門 */
export function useLatest(): () => () => boolean {
  const gate = useRef<(() => () => boolean) | null>(null);
  if (!gate.current) gate.current = latestGate();
  return gate.current;
}

export { shownFor } from "./gate";
