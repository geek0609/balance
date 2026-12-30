"use strict";
// The browser app. Forms, menus and reports all come from the server's list of
// commands, so nothing here knows a particular command well.

const app = document.getElementById("app");
const state = { me: null, forms: new Map(), menus: [], names: new Map(), company: null, gstin: "" };

function el(tag, props = {}, ...children) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (value === undefined || value === null || value === false) continue;
    if (key.startsWith("on")) node.addEventListener(key.slice(2), value);
    else if (key === "class") node.className = value;
    else if (key in node && key !== "list" && key !== "form") node[key] = value;
    else node.setAttribute(key, value === true ? "" : value);
  }
  node.append(...children.flat().filter((child) => child !== null && child !== undefined));
  return node;
}

class Refused extends Error {}

async function call(path, body) {
  let reply;
  try {
    reply = await fetch(path, body === undefined ? {} : {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
  } catch {
    throw new Refused("Balance does not answer. Check that it is still running on the other computer.");
  }
  if (reply.ok) return reply;
  const problem = (await reply.json().catch(() => ({}))).error || "Something went wrong";
  if (reply.status === 401 && path !== "/api/login") {
    door(problem === "Sign in first" ? "" : problem);
  }
  throw new Refused(problem);
}
const ask = async (path, body) => (await call(path, body)).json();

let toastTimer;
function toast(text) {
  const node = document.getElementById("toast");
  node.textContent = text;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (node.textContent = ""), 5000);
}

// Signing in

function door(problem) {
  state.me = null;
  const note = el("div", { class: "said bad", role: "alert", hidden: !problem }, problem || "");
  const user = el("input", { id: "user", autocomplete: "username", required: true });
  const password = el("input", { id: "password", type: "password", autocomplete: "current-password", required: true });
  const button = el("button", { class: "primary" }, "Sign in");
  app.replaceChildren(el("div", { class: "door" },
    el("img", { src: "/icon.svg", alt: "" }),
    el("h1", {}, "Balance"),
    note,
    el("form", {
      onsubmit: async (event) => {
        event.preventDefault();
        button.disabled = true;
        try {
          await call("/api/login", { user: user.value, password: password.value });
          await enter();
        } catch (error) {
          note.textContent = error.message;
          note.hidden = false;
          button.disabled = false;
          password.select();
        }
      },
    },
    el("div", { class: "field" }, el("label", { htmlFor: "user" }, "Name"), user),
    el("div", { class: "field" }, el("label", { htmlFor: "password" }, "Password"), password),
    button)));
  user.focus();
}

async function start() {
  const key = new URLSearchParams(location.hash.slice(1)).get("key");
  if (key) {
    history.replaceState(null, "", "/");
    try {
      await call("/api/login", { key });
    } catch (error) {
      return door(error.message);
    }
  }
  try {
    await enter();
  } catch (error) {
    door(error.message === "Sign in first" ? "" : error.message);
  }
}

async function enter() {
  const [me, list] = await Promise.all([ask("/api/me"), ask("/api/forms")]);
  state.me = me;
  state.menus = list.menus;
  state.forms = new Map(list.forms.map((form) => [form.name, form]));
  const kept = Number(localStorage.getItem("company"));
  state.company = me.companies.find((c) => c.id === kept) || me.companies[0] || null;
  state.gstin = "";
  state.names.clear();
  frame();
  route();
}

// The frame around every page

const PAGES = ["Dashboard", "Entry", "Reports", "GST and TDS", "Banking", "Users and security", "Everything"];

function frame() {
  const companies = el("select", {
    id: "company",
    onchange: () => {
      state.company = state.me.companies.find((c) => c.id === Number(companies.value));
      localStorage.setItem("company", companies.value);
      state.gstin = "";
      state.names.clear();
      frame();
      route();
    },
  }, state.me.companies.map((c) => el("option", { value: c.id, selected: c === state.company }, c.name)));
  const several = state.company?.registrations.length > 0;
  const gstin = several && el("select", {
    id: "gstin",
    onchange: () => {
      state.gstin = gstin.value;
      route();
    },
  }, el("option", { value: "" }, "Main"),
  state.company.registrations.map((name) => el("option", { value: name, selected: name === state.gstin }, name)));
  const secured = state.me.role === "owner" || state.me.role === "Owner" || !state.me.user;
  app.replaceChildren(el("div", { class: "shell" },
    el("nav", { "aria-label": "Main" },
      el("div", { class: "brand" }, el("img", { src: "/icon.svg", alt: "" }), "Balance"),
      el("label", { htmlFor: "company" }, "Company"), companies,
      several ? el("label", { htmlFor: "gstin" }, "Work under GSTIN") : null, several ? gstin : null,
      el("button", { class: "find", onclick: palette }, "Go to…", el("kbd", {}, "Ctrl K")),
      PAGES.filter((page) => page !== "Users and security" || secured).map((page) =>
        el("button", { "data-page": page, onclick: () => go(page) }, page)),
      el("div", { class: "who" }, state.me.user ? state.me.user + " · " + state.me.role : "No users",
        state.me.user ? el("br") : null,
        state.me.user ? el("button", {
          onclick: async () => {
            await call("/api/logout", {}).catch(() => {});
            door("");
          },
        }, "Sign out") : null)),
    el("main", { id: "main", tabIndex: -1 })));
}

// Addresses: #Page, or #run/command?option=value

function go(page) {
  const to = "#" + encodeURIComponent(page);
  if (location.hash === to) route();
  else location.hash = to;
}
function open(command, values = {}) {
  const to = "#run/" + encodeURIComponent(command) + "?" + new URLSearchParams(values);
  if (location.hash === to) route();
  else location.hash = to;
}

async function route() {
  if (!state.me) return;
  const main = document.getElementById("main");
  const hash = location.hash.slice(1);
  const running = hash.startsWith("run/");
  let page = running ? "" : decodeURIComponent(hash) || "Dashboard";
  if (!running && !PAGES.includes(page)) page = "Dashboard";
  for (const button of document.querySelectorAll("nav [data-page]")) {
    if (button.dataset.page === page) button.setAttribute("aria-current", "page");
    else button.removeAttribute("aria-current");
  }
  window.scrollTo(0, 0);
  if (!state.company) {
    main.replaceChildren(el("h1", {}, "There are no companies yet"),
      el("p", { class: "about" }, "Create the first one on the computer that has the books, with the app or balance-cli company create."));
  } else if (running) {
    const [command, query] = hash.slice(4).split("?");
    const form = state.forms.get(decodeURIComponent(command));
    if (form) screen(main, form, new URLSearchParams(query));
    else main.replaceChildren(el("h1", {}, "This is not available in the browser"));
  } else if (page === "Dashboard") {
    dashboard(main);
  } else {
    menu(main, page);
  }
}

const ENTRY = [
  { heading: "Sales", items: [
    ["Sales invoice", "invoice create", { kind: "sale" }],
    ["Receipt from a customer", "party receive"],
    ["Counter sale", "pos sale"],
    ["Quotation", "quotation create"],
    ["Order", "order create"],
    ["Delivery or receipt note", "note create"],
    ["Return or credit note", "invoice return"],
  ] },
  { heading: "Purchases", items: [
    ["Purchase invoice", "invoice create", { kind: "purchase" }],
    ["Purchase from a PDF or photo", "bill enter"],
    ["Payment to a supplier", "party pay"],
  ] },
  { heading: "Accounts", items: [
    ["Payment", "voucher post", { type: "Payment" }],
    ["Receipt", "voucher post", { type: "Receipt" }],
    ["Contra", "voucher post", { type: "Contra" }],
    ["Journal", "voucher post", { type: "Journal" }],
    ["Vouchers", "voucher list"],
    ["Invoices", "invoice list"],
  ] },
  { heading: "Stock", items: [
    ["Stock journal", "stock journal"],
    ["Transfer between godowns", "item transfer"],
    ["Physical count", "stock count"],
  ] },
  { heading: "Masters", items: [
    ["Ledger", "ledger create"],
    ["Account group", "group create"],
    ["Stock item", "item create"],
    ["Cost centre", "centre create"],
  ] },
];

function menu(main, page) {
  let groups;
  if (page === "Entry") {
    groups = ENTRY;
  } else if (page === "Everything") {
    const byGroup = new Map();
    for (const form of state.forms.values()) {
      const group = form.name.split(" ")[0];
      if (!byGroup.has(group)) byGroup.set(group, []);
      byGroup.get(group).push([form.name.split(" ").slice(1).join(" ") || form.name, form.name]);
    }
    groups = [...byGroup].map(([heading, items]) => ({ heading: capital(heading), items: items.map(([a, b]) => [capital(a), b]) }));
  } else {
    groups = state.menus.find((m) => m.name === page).groups.map((group) => ({
      heading: group.heading,
      items: group.items.filter((name) => state.forms.has(name)).map((name) => [state.forms.get(name).title, name]),
    }));
  }
  main.replaceChildren(el("h1", {}, page), el("p", { class: "about" }), el("div", { class: "menu" },
    groups.filter((group) => group.items.length).map((group) => el("section", {}, el("h2", {}, group.heading), el("ul", {},
      group.items.filter(([, command]) => state.forms.has(command)).map(([title, command, values]) => el("li", {},
        el("button", { class: "link", title: state.forms.get(command).about, onclick: () => open(command, page === "Entry" ? { ...values, title } : values) }, title))))))));
}

// A sentence such as "paid 5000 rent from HDFC" is an entry, not a search.
const spoken = (text) => /^\s*(paid|pay|spent|gave|received|receive|recd|got|collected|deposited?|withdrew|withdraw|transfer(red)?|moved|sold|sell|bought|buy|purchased|debit)\b.*\d/i.test(text);

// Save or take back at once, say so, and show the page as it is now.
async function act(command, args) {
  try {
    toast((await run(command, args)).value?.message || "Done");
    state.names.clear();
    route();
  } catch (error) {
    toast(error.message);
  }
}

const capital = (text) => (text.charAt(0).toUpperCase() + text.slice(1)).replaceAll("-", " ").replaceAll("_", " ");

function run(command, args, more = {}) {
  return ask("/api/run", {
    command,
    args,
    company: String(state.company.id),
    gst_registration: state.gstin || undefined,
    format: "view",
    ...more,
  });
}

function rupees(text) {
  const [whole, part] = text.replace("-", "").split(".");
  const head = whole.slice(0, -3).replace(/\B(?=(\d\d)+$)/g, ",");
  return (text.startsWith("-") ? "-" : "") + (head ? head + "," : "") + whole.slice(-3) + "." + (part || "00");
}

async function dashboard(main) {
  main.replaceChildren(el("h1", {}, state.company.name), el("p", { class: "about" }, "Loading…"));
  const at = location.hash;
  try {
    const [summary, todo, book] = await Promise.all([
      run("report summary", {}),
      run("todo", {}).catch(() => null),
      run("report day-book", { from: daysAgo(14) }),
    ]);
    if (location.hash !== at) return;
    const s = summary.value;
    const bills = (side) => side.bills + (side.bills === 1 ? " bill" : " bills");
    const figure = (name, value, note, command, values, late) => el("button", { onclick: () => open(command, values) },
      el("span", {}, name), el("strong", {}, value), el("span", { class: late ? "late" : "" }, note));
    const owed = (name, side, values) => figure(name, rupees(side.outstanding),
      side.overdue_bills ? rupees(side.overdue) + " overdue" : side.bills ? bills(side) : "Nothing open",
      "report outstanding", values, side.overdue_bills > 0);
    main.replaceChildren(
      el("h1", {}, state.company.name),
      el("p", { class: "about" }, "From " + s.from + " to " + s.to),
      el("div", { class: "figures" },
        figure("Income", rupees(s.income), "This year", "report profit-loss"),
        figure(s.profit.startsWith("-") ? "Loss" : "Profit", rupees(s.profit.replace("-", "")), "Expenses " + rupees(s.expenses), "report profit-loss"),
        owed("Customers owe", s.receivable, { kind: "sale" }),
        owed("Owed to suppliers", s.payable, { kind: "purchase" }),
        figure("Items to reorder", String(s.low_stock_items), "At their reorder level or below", "report reorder")),
      todo?.table.rows.length ? el("section", { class: "panel" }, el("h2", {}, "To do"), el("table", { class: "todo" }, el("tbody", {}, todo.table.rows.map(({ cells: [what, number, amount, command, options] }) => {
        const values = Object.fromEntries(options ? options.split(/, (?=[a-z-]+=)/).map((pair) => pair.split(/=(.*)/).slice(0, 2)) : []);
        return el("tr", {}, el("td", {}, el("button", { class: "link", onclick: () => open(command, values) }, what)),
          el("td", { class: "number" }, number === "1" ? "" : number), el("td", { class: "number" }, amount));
      })))) : null,
      el("section", { class: "panel" }, el("h2", {}, "Last two weeks"),
        book.table.rows.length > 1 ? sheet(book.table) : el("p", { class: "about" }, "No vouchers yet. Start one from Entry.")));
  } catch (error) {
    if (state.me) main.replaceChildren(el("h1", {}, state.company.name), said(error.message, true));
  }
}

function daysAgo(count) {
  const day = new Date(state.me.today + "T00:00:00Z");
  day.setUTCDate(day.getUTCDate() - count);
  return day.toISOString().slice(0, 10);
}

const said = (text, bad) => el("div", { class: "said " + (bad ? "bad" : "good"), role: bad ? "alert" : "status" }, text);

// Names to suggest

async function names(source) {
  const key = state.company.id + "/" + source;
  if (!state.names.has(key)) {
    const query = new URLSearchParams({ source, company: "#" + state.company.id });
    state.names.set(key, ask("/api/names?" + query).catch(() => []));
  }
  return state.names.get(key);
}

let counter = 0;
function nameInput(source, value) {
  const id = "list" + ++counter;
  const list = el("datalist", { id });
  const input = el("input", { list: id, autocomplete: "off", value: value || "" });
  input.addEventListener("focus", async () => {
    const all = await names(source);
    if (!list.childElementCount) list.append(...all.map((name) => el("option", { value: name })));
  });
  return [input, list];
}

// A form and what it answers. Each field gives { node, value() }.

function draw(field, given) {
  const id = "f" + ++counter;
  const label = el("label", { htmlFor: id }, field.label + (field.required ? " *" : ""));
  // Lines have their own headings, so the way to type them on one line is no help.
  const said = field.type === "rows" || field.help.toLowerCase() === field.label.toLowerCase() ? "" : field.help;
  const help = said ? el("small", { id: id + "h" }, said) : null;
  const described = help ? { "aria-describedby": id + "h" } : {};
  const box = (kind, ...children) => el("div", { class: "field " + kind }, label, ...children, help);
  const plain = (input, ...more) => {
    input.id = id;
    if (help) input.setAttribute("aria-describedby", id + "h");
    if (field.required) input.required = true;
    return { node: box("", input, ...more), value: () => input.value.trim() || undefined };
  };
  switch (field.type) {
    case "flag": {
      const input = el("input", { type: "checkbox", id, checked: given === "true", ...described });
      return { node: el("div", { class: "field flag" }, input, label, help), value: () => input.checked || undefined };
    }
    case "choice":
      return plain(el("select", {}, field.required ? null : el("option", { value: "" }, ""),
        field.choices.map((choice) => el("option", { value: choice, selected: choice === given }, capital(choice)))));
    case "date":
      return plain(el("input", { type: "date", value: given || "" }));
    case "secret":
      return plain(el("input", { type: "password", autocomplete: "new-password" }));
    case "file": {
      const input = el("input", { type: "file" });
      if (state.dropped) input.files = state.dropped;
      state.dropped = null;
      return { ...plain(input), value: () => undefined, file: () => input.files[0] };
    }
    case "name":
      return plain(...nameInput(field.source, given));
    case "pairs":
    case "rows":
      return lines(field, label, help);
    default:
      return plain(el("input", { value: given || "", autocomplete: "off", inputMode: field.type === "amount" ? "decimal" : field.type === "number" ? "numeric" : "text" }));
  }
}

function lines(field, label, help) {
  const rows = [];
  const body = el("tbody");
  const add = () => {
    const [name, list] = nameInput(field.source);
    name.setAttribute("aria-label", "Name");
    const cells = field.keys.map((key) => el("input", { "aria-label": capital(key), autocomplete: "off", size: 8 }));
    const row = { name, cells };
    const node = el("tr", {}, el("td", {}, name, list), cells.map((cell) => el("td", {}, cell)),
      el("td", {}, el("button", {
        type: "button",
        "aria-label": "Remove this line",
        onclick: () => {
          rows.splice(rows.indexOf(row), 1);
          node.remove();
          if (!rows.length) add();
        },
      }, "×")));
    // A new line appears as soon as the last one is used.
    node.addEventListener("input", () => {
      if (rows.at(-1) === row) add();
    });
    rows.push(row);
    body.append(node);
  };
  add();
  const full = () => rows.filter((row) => [row.name, ...row.cells].some((input) => input.value.trim()));
  const first = field.source === "PayHead" ? "head" : "item";
  return {
    node: el("div", { class: "field wide" }, el("label", {}, label.textContent), el("div", { class: "lines" }, el("table", {},
      el("thead", {}, el("tr", {}, el("th", {}, "Name"), field.keys.map((key) => el("th", {}, capital(key))), el("th"))), body)), help),
    value: () => {
      const list = full().map((row) => {
        if (field.type === "pairs") return row.name.value.trim() + "=" + row.cells[0].value.trim();
        const entry = { [first]: row.name.value.trim() };
        field.keys.forEach((key, at) => {
          if (row.cells[at].value.trim()) entry[key] = row.cells[at].value.trim();
        });
        return entry;
      });
      return list.length ? list : undefined;
    },
  };
}

const read = (file) => new Promise((done, fail) => {
  const reader = new FileReader();
  reader.onload = () => done(reader.result.slice(reader.result.indexOf(",") + 1));
  reader.onerror = () => fail(new Refused("The file cannot be read"));
  reader.readAsDataURL(file);
});

// The options of an entry that are used every day. The rest fold away.
const DAILY = new Set(["date", "number", "line", "party", "debit", "credit", "amount", "bank", "narration", "item", "qty", "rate", "name", "under", "unit", "opening", "gstin", "state", "file", "create-supplier", "reason", "voucher", "out", "in", "from", "to"]);

function links(value) {
  if (!value?.voucher) return [];
  return [el("div", { class: "tools" },
    el("button", { onclick: () => open("voucher show", { voucher: value.voucher }) }, "Open the voucher"),
    el("button", { onclick: () => open("voucher print", { voucher: value.voucher }) }, "Print it"))];
}

function screen(main, form, given, shown = []) {
  const parts = form.fields.map((field) => ({ field, ...draw(field, given.get(field.name)) }));
  const result = el("div", { "aria-live": "polite" }, shown);
  const collect = async () => {
    const args = {};
    const files = {};
    for (const part of parts) {
      const value = part.value();
      if (value !== undefined) args[part.field.name] = value;
      const file = part.file?.();
      if (file) files[part.field.name] = { name: file.name, content: await read(file) };
    }
    return [args, files];
  };
  const work = async (rehearse) => {
    result.classList.add("wait");
    const at = location.hash;
    try {
      const [args, files] = await collect();
      const answer = await run(form.name, args, { files, dry_run: rehearse });
      if (location.hash !== at) return;
      result.replaceChildren(...show(form, answer, { args, files }));
      if (form.writes) {
        const message = answer.value?.message || "Done";
        result.prepend(said(rehearse ? "This would work: " + message : message));
        if (!rehearse) {
          state.names.clear();
          toast(message);
          // An empty form for the next one, so that nothing is saved twice.
          const next = new URLSearchParams(given);
          for (const name of ["voucher", "invoice", "order", "note"]) next.delete(name);
          if (args.date) next.set("date", args.date);
          screen(main, form, next, [...result.childNodes, ...links(answer.value)]);
        }
      }
    } catch (error) {
      if (state.me) result.replaceChildren(said(error.message, true));
    } finally {
      result.classList.remove("wait");
    }
  };
  // Options keep out of the way until they are wanted.
  const short = parts.length <= 8 && form.writes;
  const first = parts.filter((p) => short || p.field.required || (form.writes ? DAILY.has(p.field.name) : ["from", "to", "as-of", "month"].includes(p.field.name)));
  const others = parts.filter((p) => !first.includes(p));
  const fields = el("form", {
    class: "fields panel",
    onsubmit: (event) => {
      event.preventDefault();
      work(false);
    },
  },
  first.map((p) => p.node),
  others.length ? el("details", { class: "more", open: others.some((p) => given.has(p.field.name)) },
    el("summary", {}, "More options"), el("div", {}, others.map((p) => p.node))) : null,
  el("div", { class: "actions" },
    el("button", { class: "primary" }, form.writes ? "Save" : "Show"),
    form.writes ? el("button", { type: "button", onclick: () => fields.reportValidity() && work(true) }, "Try first") : null));
  main.replaceChildren(
    el("div", { class: "crumb" }, el("button", { class: "link", onclick: () => history.back() }, "← Back")),
    el("h1", {}, given.get("title") || form.title), el("p", { class: "about" }, form.about), fields, result);
  const complete = parts.every((p) => !p.field.required || p.value() !== undefined);
  if (!form.writes && complete) work(false);
  else fields.querySelector("input, select")?.focus();
}

const VOUCHER = [["Print", "voucher print"], ["Change", "voucher update"], ["Reverse", "voucher reverse"], ["Delete", "voucher delete"], ["Copy", "voucher copy"], ["Attach a file", "attachment add"]];

function show(form, answer, asked) {
  if (answer.table) return [toolbar(form, answer.table, asked), ...tableParts(answer.table)];
  if (answer.html !== undefined) return page(answer.html, () => fetchAs(form, asked, "pdf"));
  if (answer.mail) return draft(form, answer.mail, asked);
  if (answer.text !== undefined) {
    return [el("div", { class: "tools" }, el("button", { onclick: () => save(new Blob([answer.text]), form.name.replaceAll(" ", "-") + (/^\s*[[{]/.test(answer.text) ? ".json" : ".txt")) }, "Save as a file")),
      el("div", { class: "panel" }, el("pre", {}, answer.text))];
  }
  const facts = el("dl", { class: "facts" });
  const more = [];
  if (form.name === "voucher show") {
    const id = answer.value?.id;
    more.push(el("div", { class: "tools" }, VOUCHER.filter(([, command]) => state.forms.has(command)).map(([title, command]) =>
      el("button", { onclick: () => open(command, { voucher: id }) }, title))));
  }
  const tables = [];
  for (const [key, value] of Object.entries(answer.value || {})) {
    if (value === null || value === "" || key === "link" || (key === "message" && form.writes)) continue;
    if (Array.isArray(value) && value.length && typeof value[0] === "object") {
      const keys = [...new Set(value.flatMap(Object.keys))];
      const money = keys.map((name) => value.every((row) => /^(-?\d+\.\d\d)?$/.test(words(row[name]))));
      tables.push(el("h2", {}, capital(key)), sheet({
        columns: keys.map((name, at) => ({ name: capital(name), number: money[at] })),
        rows: value.map((row) => ({ cells: keys.map((name, at) => (money[at] && row[name] ? rupees(row[name]) : words(row[name]))), style: "" })),
      }), el("br"));
    } else if (!Array.isArray(value) || value.length) {
      facts.append(el("dt", {}, capital(key)), el("dd", {}, words(value)));
    }
  }
  if (/^https:\/\/wa\.me\//.test(answer.value?.link)) {
    more.push(el("div", { class: "tools" }, el("a", { href: answer.value.link, target: "_blank", rel: "noreferrer" }, "Open in WhatsApp")));
  }
  if (facts.childElementCount) more.push(el("div", { class: "panel" }, facts));
  return [...more, ...tables];
}

function words(value) {
  if (value === null || value === undefined) return "";
  if (value === true) return "Yes";
  if (value === false) return "No";
  if (Array.isArray(value)) return value.map(words).join(", ");
  if (typeof value === "object") return Object.entries(value).filter(([, v]) => v !== null && v !== "").map(([k, v]) => capital(k) + ": " + words(v)).join(", ");
  return String(value);
}

function save(blob, name) {
  const link = el("a", { href: URL.createObjectURL(blob), download: name });
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 60000);
}

// The same answer again in another format.
const fetchAs = (form, asked, format) => call("/api/run", {
  command: form.name, args: asked.args, files: asked.files, company: String(state.company.id),
  gst_registration: state.gstin || undefined, format,
});
async function fetchFile(form, asked, format, name) {
  try {
    save(await (await fetchAs(form, asked, format)).blob(), name + "." + format);
  } catch (error) {
    toast(error.message);
  }
}

function draft(form, mail, asked) {
  const facts = el("dl", { class: "facts" });
  for (const [name, value] of [["To", mail.to], ["Cc", mail.cc], ["Subject", mail.subject], ["Attached", mail.attachments.join(", ")]]) {
    if (value) facts.append(el("dt", {}, name), el("dd", {}, value));
  }
  return [el("div", { class: "tools" }, el("button", { class: "primary", onclick: () => fetchFile(form, asked, "eml", mail.subject) }, "Download the draft")),
    el("div", { class: "panel" }, facts, el("pre", {}, mail.message)),
    el("p", { class: "notes" }, "Open the file in your mail program, look it over and send it there.")];
}

function toolbar(form, table, asked) {
  const get = (format) => () => fetchFile(form, asked, format, table.title || "Report");
  const filter = el("input", {
    type: "search", placeholder: "Find in this report", "aria-label": "Find in this report",
    oninput: () => {
      const text = filter.value.toLowerCase();
      for (const row of document.querySelectorAll("#main .sheet tbody tr")) {
        row.hidden = !row.textContent.toLowerCase().includes(text);
      }
    },
  });
  return el("div", { class: "tools" }, filter, el("span", { class: "space" }),
    el("button", { onclick: get("xlsx") }, "Excel"), el("button", { onclick: get("csv") }, "CSV"), el("button", { onclick: get("pdf") }, "PDF"),
    el("button", {
      onclick: async () => {
        try {
          print((await (await fetchAs(form, asked, "html")).json()).html);
        } catch (error) {
          toast(error.message);
        }
      },
    }, "Print"));
}

const tableParts = (table) => [
  table.subtitle ? el("p", { class: "about" }, table.subtitle) : null,
  sheet(table),
  ...(table.notes || []).map((note) => el("p", { class: "notes" }, note)),
].filter(Boolean);

function sheet(table) {
  if (!table.rows.length) return el("div", { class: "sheet none" }, "Nothing to show for this choice.");
  const lead = (row) => {
    if (row.id === null || row.id === undefined || !state.forms.has(table.follow?.command)) return {};
    const to = () => open(table.follow.command, { [table.follow.option]: table.follow.option === "voucher" ? row.id : "#" + row.id });
    return { class: ("leads " + row.style).trim(), tabIndex: 0, onclick: to, onkeydown: (event) => event.key === "Enter" && to() };
  };
  const body = el("tbody");
  let rows = table.rows;
  let turn = 0;
  const fill = (from, mine) => {
    if (mine !== turn) return;
    body.append(...rows.slice(from, from + 500).map((row) => el("tr", { class: row.style, ...lead(row) },
      row.cells.map((cell, at) => {
        const td = el("td", { class: table.columns[at].number ? "number" : "" }, cell);
        if (at === 0 && row.indent) td.style.paddingLeft = 12 + row.indent * 18 + "px";
        return td;
      }))));
    // Rows drawn later, as after a sort, keep to what was typed in the find box.
    if (body.isConnected) document.querySelector("#main .tools input[type=search]")?.dispatchEvent(new Event("input"));
    // Long reports are drawn in pieces, so that the page answers at once.
    if (from + 500 < rows.length) setTimeout(() => fill(from + 500, mine));
  };
  fill(0, turn);
  const value = (row, at) => {
    const text = String(row.cells[at] ?? "");
    return table.columns[at].number && text ? Number(text.replace(/[^\d.-]/g, "")) : text.toLowerCase();
  };
  // Up, down, and back to the order of the report.
  const sort = (at, head) => {
    const next = { none: "ascending", ascending: "descending", descending: "none" }[head.getAttribute("aria-sort") || "none"];
    for (const other of head.parentNode.children) other.setAttribute("aria-sort", "none");
    head.setAttribute("aria-sort", next);
    rows = table.rows;
    if (next !== "none") {
      const sign = next === "ascending" ? 1 : -1;
      const plain = rows.filter((row) => row.style !== "total" && row.style !== "group");
      const some = plain.length ? plain : rows.filter((row) => row.style !== "total");
      rows = some.map((row) => ({ ...row, indent: 0 })).sort((a, b) => {
        const [x, y] = [value(a, at), value(b, at)];
        if (x === "" || y === "") return (x === "") - (y === "");
        return x < y ? -sign : x > y ? sign : 0;
      }).concat(table.rows.filter((row) => row.style === "total"));
    }
    turn += 1;
    body.replaceChildren();
    fill(0, turn);
  };
  return el("div", { class: "sheet", tabIndex: 0 }, el("table", {}, el("thead", {}, el("tr", {},
    table.columns.map((column, at) => el("th", { scope: "col", class: column.number ? "number" : "" },
      el("button", { type: "button", class: "sort", title: "Sort by this column", onclick: (event) => sort(at, event.currentTarget.parentNode) }, column.name))))), body));
}

// Printed pages are shown without letting them run anything.
function page(html, pdf) {
  const frame = el("iframe", { class: "page", title: "Page to print", sandbox: "allow-same-origin allow-modals", srcdoc: html });
  return [el("div", { class: "tools" },
    el("button", { class: "primary", onclick: () => frame.contentWindow.print() }, "Print"),
    el("button", { onclick: () => save(new Blob([html], { type: "text/html" }), "page.html") }, "Save"),
    el("button", { onclick: async () => { try { save(await (await pdf()).blob(), "page.pdf"); } catch (error) { toast(error.message); } } }, "PDF")), frame];
}
function print(html) {
  const frame = el("iframe", { sandbox: "allow-same-origin allow-modals", srcdoc: html, style: "position:fixed;width:0;height:0;border:0" });
  frame.onload = () => {
    frame.contentWindow.print();
    setTimeout(() => frame.remove(), 60000);
  };
  document.body.append(frame);
}

// Ctrl K

function palette() {
  if (!state.me || document.querySelector("dialog")) return;
  const all = [
    ...ENTRY.flatMap((group) => group.items).filter(([, command]) => state.forms.has(command)).map(([title, command, values]) => ({ title, note: "Entry", act: () => open(command, { ...values, title }) })),
    ...PAGES.map((title) => ({ title, note: "Page", act: () => go(title) })),
    ...[...state.forms.values()].map((form) => ({ title: form.title, note: form.about, act: () => open(form.name) })),
  ];
  let found = [];
  let marked = 0;
  let waiting;
  const list = el("ul", { role: "listbox", id: "found" });
  const paint = () => {
    list.replaceChildren(...found.map((item, at) => el("li", { role: "option", "aria-selected": String(at === marked), onclick: () => choose(at) }, item.title, el("small", {}, item.note))));
    list.children[marked]?.scrollIntoView({ block: "nearest" });
  };
  const choose = (at) => {
    if (found[at]?.wrong) return;
    box.close();
    found[at]?.act();
  };
  const search = () => {
    const text = input.value.toLowerCase().split(/\s+/).filter(Boolean);
    const fits = (words) => text.every((word) => words.toLowerCase().includes(word));
    found = all.filter((item) => fits(item.title));
    found.push(...all.filter((item) => !found.includes(item) && fits(item.title + " " + item.note)));
    found = found.slice(0, 40);
    const wanted = input.value.trim();
    if (wanted.length > 1) found.push({ title: `Find “${wanted}” in the books`, note: "Ledgers, vouchers, amounts, cheques", act: () => open("find", { text: [wanted] }) });
    marked = 0;
    clearTimeout(waiting);
    if (spoken(input.value)) {
      const typed = input.value.trim();
      const item = { title: typed, note: "…", act: () => act("enter", { text: [typed] }) };
      found.unshift(item);
      waiting = setTimeout(async () => {
        try {
          const answer = await run("enter", { text: [typed], show: true }, { dry_run: true });
          item.note = "Enter: " + answer.value.message;
        } catch (error) {
          item.note = error.message;
          // Keep the words, so that they can be put right.
          item.wrong = true;
        }
        if (found[0] === item) paint();
      }, 200);
    }
    paint();
  };
  const input = el("input", {
    placeholder: "Go to a report or form, or type an entry: paid 5000 rent from HDFC", "aria-label": "Go to", role: "combobox", "aria-controls": "found", "aria-expanded": "true",
    oninput: search,
    onkeydown: (event) => {
      if (event.key === "ArrowDown") marked = Math.min(marked + 1, found.length - 1);
      else if (event.key === "ArrowUp") marked = Math.max(marked - 1, 0);
      else if (event.key === "Enter") return choose(marked);
      else return undefined;
      event.preventDefault();
      return paint();
    },
  });
  const box = el("dialog", { onclose: () => box.remove(), onclick: (event) => event.target === box && box.close() }, input, list);
  document.body.append(box);
  box.showModal();
  search();
}

// A file dropped on the page opens the form that reads it.
document.addEventListener("dragover", (event) => {
  if (event.dataTransfer.types.includes("Files")) event.preventDefault();
});
document.addEventListener("drop", (event) => {
  if (!event.dataTransfer.files.length || event.target.closest?.("input[type=file]")) return;
  event.preventDefault();
  if (!state.company) return;
  const kind = event.dataTransfer.files[0].name.split(".").pop().toLowerCase();
  const command = ["pdf", "png", "jpg", "jpeg", "tif", "tiff"].includes(kind) ? "bill enter" : ["csv", "xls", "xlsx", "txt"].includes(kind) ? "bank import" : null;
  if (!command) return toast("Drop a bill as PDF or photo, or a bank statement as CSV or Excel");
  state.dropped = event.dataTransfer.files;
  open(command);
});

document.addEventListener("keydown", (event) => {
  if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "k") {
    event.preventDefault();
    palette();
  }
  // While something is typed, the keys belong to the text.
  const typing = event.target.closest?.("input, textarea, select, dialog, iframe");
  if (state.me && !typing && (event.ctrlKey || event.metaKey) && ["z", "y"].includes(event.key.toLowerCase())) {
    event.preventDefault();
    act(event.key.toLowerCase() === "y" || event.shiftKey ? "redo" : "undo", {});
  }
});
window.addEventListener("hashchange", route);
start();
