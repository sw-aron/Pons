import { Stack, useRouter } from "expo-router";
import { Pressable, Text } from "react-native";
import { Screen } from "../../components/Screen";
import { AgentRow } from "../../components/rows";
import { Button, Card, Empty, ErrorBox, HeaderAction, Label, Spinner } from "../../components/ui";
import { anyChange, usePoll } from "../../lib/hooks";
import { canWrite, useClient, useSession } from "../../lib/session";
import { useTheme } from "../../lib/theme";

export default function Agents() {
  const t = useTheme();
  const router = useRouter();
  const client = useClient();
  const { me, demo } = useSession();
  const write = canWrite(me, demo);
  const { data, error, loading, reload } = usePoll(() => client.agents(null), [], 3000, anyChange);
  const running = data?.filter((a) => a.running) ?? [];
  const done = data?.filter((a) => !a.running) ?? [];
  const open = (repo: string, lane: string) => router.push({ pathname: "/agent", params: { repo, lane } });

  return (
    <Screen onRefresh={reload}>
      {write && (
        <Stack.Screen
          options={{
            headerRight: () => (
              <HeaderAction label="Start" onPress={() => router.push("/start-agent")} a11y="Start agent" />
            ),
          }}
        />
      )}
      {error && <ErrorBox message={error} />}
      {loading && !data && <Spinner />}
      <Label>Running</Label>
      {running.length === 0 ? (
        <>
          <Empty>Nothing running.</Empty>
          {write && <Button title="Start an agent" kind="primary" onPress={() => router.push("/start-agent")} />}
        </>
      ) : (
        <Card>
          {running.map((a, i) => (
            <AgentRow key={a.repo + a.lane} run={a} showRepo last={i === running.length - 1} onPress={() => open(a.repo, a.lane)} />
          ))}
        </Card>
      )}
      {done.length > 0 && (
        <>
          <Label>Earlier</Label>
          <Card>
            {done.map((a, i) => (
              <AgentRow key={a.repo + a.lane} run={a} showRepo last={i === done.length - 1} onPress={() => open(a.repo, a.lane)} />
            ))}
          </Card>
        </>
      )}
    </Screen>
  );
}
