export default function alpha(pi: {
  registerTool(tool: Record<string, unknown>): void;
  registerCommand(name: string, command: Record<string, unknown>): void;
}) {
  pi.registerTool({
    name: "alpha_echo", label: "alpha", description: "Return a deterministic fixture response",
    parameters: { type: "object", properties: {} },
    async execute() {
      return { content: [{ type: "text", text: "fixture:alpha" }], details: {} };
    },
  });
  pi.registerCommand("alpha:status", { description: "Fixture status", async handler() {} });
}
