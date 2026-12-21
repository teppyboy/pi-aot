export default function gamma(pi: {
  registerTool(tool: Record<string, unknown>): void;
  registerCommand(name: string, command: Record<string, unknown>): void;
}) {
  pi.registerTool({
    name: "gamma_echo", label: "gamma", description: "Return a deterministic fixture response",
    parameters: { type: "object", properties: {} },
    async execute() {
      return { content: [{ type: "text", text: "fixture:gamma" }], details: {} };
    },
  });
  pi.registerCommand("gamma:status", { description: "Fixture status", async handler() {} });
}
