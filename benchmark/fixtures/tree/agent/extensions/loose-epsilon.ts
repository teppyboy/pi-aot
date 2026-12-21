import { writeFileSync } from "node:fs";

export default function epsilon(pi: {
  on(event: "session_start", handler: () => void): void;
  getAllTools(): { name: string }[];
  registerTool(tool: Record<string, unknown>): void;
  registerCommand(name: string, command: Record<string, unknown>): void;
}) {
  const path = process.env.PI_AOT_BENCH_REGISTRATION_FILE;
  if (path) {
    pi.on("session_start", () => {
      const tools = pi.getAllTools().map(tool => tool.name);
      writeFileSync(path, JSON.stringify({ tools, pid: process.env.PI_AOT_BENCH_NATIVE ? process.pid : undefined }), { flag: "wx" });
    });
  }
  pi.registerTool({
    name: "epsilon_check", label: "epsilon", description: "Return a deterministic fixture response",
    parameters: { type: "object", properties: {} },
    async execute() {
      return { content: [{ type: "text", text: "fixture:epsilon" }], details: {} };
    },
  });
  pi.registerCommand("epsilon:check", { description: "Fixture status", async handler() {} });
}
