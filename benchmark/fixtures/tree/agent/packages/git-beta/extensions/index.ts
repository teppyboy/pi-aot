export default function beta(pi: {
  registerTool(tool: Record<string, unknown>): void;
  registerCommand(name: string, command: Record<string, unknown>): void;
}) {
  pi.registerTool({
    name: "beta_time", label: "beta", description: "Return a deterministic fixture response",
    parameters: { type: "object", properties: {} },
    async execute() {
      return { content: [{ type: "text", text: "fixture:beta" }], details: {} };
    },
  });
  pi.registerCommand("beta:sync", { description: "Fixture status", async handler() {} });
}
