export default function delta(pi: {
  registerTool(tool: Record<string, unknown>): void;
  registerCommand(name: string, command: Record<string, unknown>): void;
}) {
  pi.registerTool({
    name: "delta_inspect", label: "delta", description: "Return a deterministic fixture response",
    parameters: { type: "object", properties: {} },
    async execute() {
      return { content: [{ type: "text", text: "fixture:delta" }], details: {} };
    },
  });
  pi.registerCommand("delta:ping", { description: "Fixture status", async handler() {} });
}
