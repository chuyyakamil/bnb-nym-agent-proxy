import { h } from "./dom.ts";
import type { Payments } from "./payments-file.ts";

const EXPLORER = "https://testnet.bscscan.com";

export function agentSection(paidOnTestnet: boolean): HTMLElement {
  return h(
    "section",
    { id: "agent" },
    h("h2", null, "What an AI agent gets"),
    h("p", { class: "lead" }, "Tools to read chain state and to pay in BNB from a vault contract. The contract, not the agent, enforces these rules:"),
    h(
      "ul",
      { class: "rules" },
      h("li", null, "Each payment has a limit, and so does each day."),
      h("li", null, "Only recipients the owner has allowed can be paid."),
      h("li", null, "A payment reference that was already paid is refused."),
    ),
    h("p", { class: "outcome" }, "These payments are public onchain: anyone can see the vault, the recipient and the amount."),
    h("p", { class: "outcome" }, "Payments are off by default.", !paidOnTestnet && " They have been tested on a local chain only, never over the mixnet."),
  );
}

export function paymentsSection(p: Payments | null): HTMLElement | null {
  if (p === null) return null;
  const link = (path: string, text: string) => h("a", { class: "host", href: `${EXPLORER}/${path}/${text}`, rel: "noreferrer" }, text);
  const rows = (list: Payments["transactions"]) => list.map((t) => h("li", null, t.note && h("span", null, t.note), link("tx", t.hash)));
  const [payment, ...setup] = p.transactions;
  if (!payment) return null;
  return h(
    "section",
    { id: "payments" },
    h("h2", null, "One agent payment on BSC testnet"),
    h("p", { class: "lead" }, "One payment of 0.00001 tBNB (test coins) from the vault, sent through Nym to our own second address."),
    h("ul", { class: "payments agent-payment" }, ...rows([payment])),
    h("p", { class: "outcome" }, "The route comes from the proxy's own log. No packet capture ran during this payment. One payment does not show how often payments succeed."),
    h("h3", null, "Setup by the vault owner"),
    h("ul", { class: "payments" }, h("li", null, h("span", null, "Vault address"), link("address", p.vault)), ...rows(setup)),
  );
}
