type API = {
  registerTool(tool: Record<string, unknown>): void;
  registerCommand(name: string, command: Record<string, unknown>): void;
};

export function report(pi: API, name: string, value: number, unit: string) {
  const text = `${name}: ${value.toFixed(2)} ${unit}`;
  pi.registerTool({
    name, label: name, description: `Report synthetic ${name} in ${unit}`,
    parameters: { type: "object", properties: {} },
    async execute() {
      return { content: [{ type: "text", text }], details: { value, unit } };
    },
  });
  pi.registerCommand(`${name}:report`, {
    description: `Show ${name}`,
    async handler(_args: string, ctx: { ui: { notify(message: string): void } }) {
      ctx.ui.notify(text);
    },
  });
}
