import { useFocusEffect, useRouter } from "expo-router";
import { useCallback, useLayoutEffect, useRef } from "react";
import { useSession } from "./session";
import { handoff, type ThreadMemory } from "./threadMemory";

/** Only a composer submit can start a new conversation. Retiring a selection
 * leaves accepted work running but prevents a delayed reply from navigating. */
export function useHandoff(memory: ThreadMemory) {
  const { client, host, me } = useSession();
  const router = useRouter();
  const active = useRef(0);
  const hostId = host?.id;
  const owner = me?.effective === "owner";
  useLayoutEffect(() => () => { active.current++; }, [client, memory, hostId, owner]);
  useFocusEffect(useCallback(() => {
    active.current++;
    return () => { active.current++; };
  }, []));

  return (text: string, attachmentCount = 0) => {
    const generation = active.current;
    return handoff(memory, text, attachmentCount, owner && hostId ? client.threads : undefined,
      () => active.current === generation,
      id => {
        if (hostId) router.push({ pathname: "/thread", params: { id, hostId } });
      });
  };
}
