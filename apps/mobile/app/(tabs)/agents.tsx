import { useRouter } from "expo-router";
import { Screen } from "../../components/Screen";
import { AgentRow } from "../../components/rows";
import { Button, Card, Empty, ErrorBox, Label, Spinner } from "../../components/ui";
import { client } from "../../lib/client";
import { usePoll } from "../../lib/hooks";

export default function Agents() {
  const router = useRouter();
  const { data, error, loading, reload } = usePoll(() => client.agents(null), [], 2000);
  const running = data?.filter((a) => a.running) ?? [];
  const done = data?.filter((a) => !a.running) ?? [];
  const open = (repo: string, lane: string) => router.push({ pathname: "/agent", params: { repo, lane } });

  return (
    <Screen onRefresh={reload}>
      {error && <ErrorBox message={error} />}
      {loading && !data && <Spinner />}
      <Label>Running</Label>
      {running.length === 0 ? (
        <>
          <Empty>Nothing running.</Empty>
          <Button title="Start an agent" kind="primary" onPress={() => router.push("/start-agent")} />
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
