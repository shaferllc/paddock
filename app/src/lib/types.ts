/** A routable page. `home` is the sidebar item it lives under; `tab` puts it in that item's tab strip. */
export interface Screen {
  id: string; title: string; home: string; icon: string; keywords?: string;
  /** Label in the tab strip of its home. Pages without one are reached from a row or the palette. */
  tab?: string;
  /** Detail pages show a Back button to this screen id. */
  parent?: string;
  /** Hide the page unless this `dpl` subcommand exists. */
  needs?: string; hidden?: boolean;
  render: () => Promise<Node>;
}
/** A sidebar item. `to` is the page it opens. */
export interface NavItem { id: string; title: string; icon: string; to: string }
