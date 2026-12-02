export interface Screen {
  id: string; title: string; group: "Sites" | "Runtimes" | "Services" | "Debug" | "System"; icon: string; keywords?: string;
  /** Hide the nav item unless this `dpl` subcommand exists. */
  needs?: string; hidden?: boolean;
  render: () => Promise<Node>;
}
