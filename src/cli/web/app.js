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
      state.bank = "";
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
  state.dirty = false;
  closePicker();
  if (document.getElementById("toast")?.textContent.startsWith("This entry is not saved")) toast("");
  if (!state.company) {
    main.replaceChildren(el("h1", {}, "There are no companies yet"),
      el("p", { class: "about" }, "Create the first one on the computer that has the books, with the app or balance-cli company create."));
  } else if (running) {
    const [command, query] = hash.slice(4).split("?");
    const form = state.forms.get(decodeURIComponent(command));
    const given = new URLSearchParams(query);
    if (form?.name === "voucher update" && given.get("voucher")) return change(main, given);
    if (form) {
      screen(main, form, given);
      if (form.name === "voucher delete" && given.get("voucher")) about(main, given.get("voucher"));
    } else main.replaceChildren(el("h1", {}, "This is not available in the browser"));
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

const entryNamed = (title) => ENTRY.flatMap((group) => group.items).find((item) => item[0] === title);
const KEYS = {
  F4: entryNamed("Contra"),
  F5: entryNamed("Payment"),
  F6: entryNamed("Receipt"),
  F7: entryNamed("Journal"),
  F8: entryNamed("Sales invoice"),
  F9: entryNamed("Purchase invoice"),
};
const keyOf = (title) => Object.keys(KEYS).find((key) => KEYS[key][0] === title);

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
        el("button", { class: "link", title: state.forms.get(command).about, onclick: () => open(command, page === "Entry" ? { ...values, title } : values) }, title), page === "Entry" && keyOf(title) ? el("kbd", {}, keyOf(title)) : null)))))));
}

// A sentence such as "paid 5000 rent from HDFC" is an entry, not a search.
const spoken = (text) => /^\s*(paid|pay|spent|gave|received|receive|recd|got|collected|deposited?|withdrew|withdraw|transfer(red)?|moved|sold|sell|bought|buy|purchased|debit)\b.*\d/i.test(text);

// Save or take back at once, say so, and show the page as it is now.
async function act(command, args) {
  try {
    toast((await run(command, args)).value?.message || "Done");
    state.names.clear();
    // A half-typed entry stays as it is.
    if (!state.dirty) route();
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

// One list of choices for whichever name is being typed.
const CREATE = { Ledger: "ledger create", Party: "ledger create", Money: "ledger create", StockItem: "item create", CostCentre: "centre create", Unit: "unit create", Godown: "godown create" };
const picker = { list: null, input: null, found: [], marked: -1 };

function closePicker() {
  picker.list?.remove();
  picker.input?.setAttribute("aria-expanded", "false");
  picker.list = picker.input = null;
}

function matches(all, typed) {
  const text = typed.trim().toLowerCase();
  if (!text) return all.slice(0, 60);
  const words = text.split(/\s+/);
  const rank = (name) => {
    const low = name.toLowerCase();
    if (low === text) return 0;
    if (low.startsWith(text)) return 1;
    if (words.every((word) => low.split(/[\s./&-]+/).some((part) => part.startsWith(word)))) return 2;
    return words.every((word) => low.includes(word)) ? 3 : 9;
  };
  return all.map((name) => [rank(name), name]).filter(([at]) => at < 9).sort((a, b) => a[0] - b[0]).slice(0, 60).map(([, name]) => name);
}

const FACTS = { Ledger: "Ledger", Party: "Ledger", Money: "Ledger", StockItem: "StockItem" };
async function facts(source, name) {
  const field = (label) => [...document.querySelectorAll("form.fields .field")].find((node) => node.querySelector("label")?.textContent.startsWith(label))?.querySelector("input, select")?.value || "";
  const query = new URLSearchParams({ source: FACTS[source], company: "#" + state.company.id, name, party: field("Party"), kind: field("Kind"), date: state.date || "" });
  return ask("/api/facts?" + query);
}

// `tell` hears what is known of the name once it is chosen.
function nameInput(source, value, tell) {
  const input = el("input", { role: "combobox", "aria-expanded": "false", "aria-autocomplete": "list", autocomplete: "off", value: value || "" });
  const canCreate = state.forms.has(CREATE[source]);
  const paint = () => {
    const box = input.getBoundingClientRect();
    if (!picker.list) picker.list = el("ul", { class: "choices", role: "listbox", id: "choices", onmousedown: (event) => event.preventDefault() });
    (input.closest("dialog") || document.body).append(picker.list);
    input.setAttribute("aria-controls", "choices");
    input.setAttribute("aria-expanded", "true");
    picker.list.replaceChildren(...picker.found.map((choice, at) => el("li", {
      role: "option",
      class: choice.create ? "create" : "",
      "aria-selected": String(at === picker.marked),
      onclick: () => (choice.create ? create(source, input) : (take(at), next(input))),
    }, choice.create ? "Create " + (input.value.trim() ? "“" + input.value.trim() + "”" : "a new one") : choice.name, choice.create ? el("small", {}, "Alt C") : null)));
    const below = innerHeight - box.bottom;
    Object.assign(picker.list.style, { left: box.left + "px", minWidth: Math.max(box.width, 240) + "px" }, below < 260 && box.top > below
      ? { bottom: innerHeight - box.top + 2 + "px", top: "auto" } : { top: box.bottom + 2 + "px", bottom: "auto" });
    picker.list.children[picker.marked]?.scrollIntoView({ block: "nearest" });
  };
  const show = async (typed) => {
    const all = await names(source);
    if (document.activeElement !== input) return;
    if (picker.input !== input) closePicker();
    picker.input = input;
    const found = matches(all, typed);
    const exact = found.some((name) => name.toLowerCase() === typed.trim().toLowerCase());
    picker.found = found.map((name) => ({ name })).concat(canCreate && !exact ? [{ create: true }] : []);
    // Nothing is chosen in an empty box, so that Enter can pass it by.
    picker.marked = typed.trim() ? 0 : -1;
    if (picker.found.length) paint();
    else closePicker();
  };
  const take = (at) => {
    input.value = picker.found[at].name;
    closePicker();
    input.dispatchEvent(new Event("input", { bubbles: true }));
    closePicker();
  };
  input.addEventListener("focus", () => {
    input.select();
    if (!input.value) show("");
  });
  input.addEventListener("input", (event) => event.isTrusted && show(input.value));
  let asked = value || "";
  input.addEventListener("blur", async () => {
    if (picker.input === input) closePicker();
    const name = input.value.trim();
    if (!tell || !FACTS[source] || name === asked) return;
    asked = name;
    const known = name ? await facts(source, name).catch(() => null) : null;
    if (input.value.trim() === name) tell(known);
  });
  input.addEventListener("keydown", (event) => {
    if (event.altKey && event.code === "KeyC" && canCreate) {
      event.preventDefault();
      return create(source, input);
    }
    const up = event.key === "ArrowUp";
    if (up || event.key === "ArrowDown") {
      event.preventDefault();
      if (picker.input !== input) return show(input.value);
      picker.marked = Math.max(0, Math.min(picker.marked + (up ? -1 : 1), picker.found.length - 1));
      return paint();
    }
    if (picker.input !== input) return undefined;
    if (event.key === "Escape") {
      event.stopPropagation();
      event.preventDefault();
      return closePicker();
    }
    if ((event.key === "Enter" || event.key === "Tab") && picker.marked >= 0) {
      if (!picker.found[picker.marked].create) take(picker.marked);
      else if (event.key === "Enter") {
        event.preventDefault();
        event.stopPropagation();
        create(source, input);
      }
    }
    return undefined;
  });
  return [input];
}

// Add a missing ledger or item without leaving the entry.
function create(source, input) {
  const form = state.forms.get(CREATE[source]);
  closePicker();
  const inside = el("div");
  const box = el("dialog", { class: "create", onclose: () => { if (box.isConnected) input.focus(); box.remove(); } }, inside);
  document.body.append(box);
  box.showModal();
  const typed = input.value.trim();
  const kind = document.querySelector("form.fields select")?.value;
  const under = source === "Money" ? "Bank Accounts" : source !== "Party" ? "" : /pay|purchase/.test(location.hash + kind) ? "Sundry Creditors" : "Sundry Debtors";
  screen(inside, form, new URLSearchParams({ ...(typed && { name: typed }), ...(under && { under }) }), [], (args) => {
    input.value = args.name || args.symbol || typed;
    box.remove();
    input.dispatchEvent(new Event("input", { bubbles: true }));
    next(input);
  });
}

// Enter goes to the next box, and past the lines from an empty one.
function next(from) {
  const form = from.closest("form");
  if (!form) return;
  const row = from.closest(".lines tr");
  const empty = row && from === row.querySelector("input") && ![...row.querySelectorAll("input")].some((input) => input.value.trim());
  const table = empty ? from.closest(".lines") : null;
  const boxes = [...form.querySelectorAll("input, select, button.primary")].filter((node) => node === from
    || (!node.disabled && node.tabIndex >= 0 && !node.closest("details:not([open])") && node.offsetParent && !(table && table.contains(node))));
  const to = boxes[boxes.indexOf(from) + 1];
  to?.focus();
  if (to?.select && to.type !== "checkbox") to.select();
}

// Dates are typed short: 5, 5-4, 5-4-26, 0504 or t for today. A day alone is of
// the month last used, and a day and month of its financial year.
const iso = (y, m, d) => {
  const day = new Date(Date.UTC(y, m - 1, d));
  return y > 1900 && day.getUTCMonth() === m - 1 && day.getUTCDate() === d ? day.toISOString().slice(0, 10) : null;
};
function parseDay(text, base) {
  const typed = text.trim().toLowerCase();
  if (/^\d{4}-\d\d-\d\d$/.test(typed)) return typed;
  if (["t", "today"].includes(typed)) return state.me.today;
  if (["y", "yesterday"].includes(typed)) return daysAgo(1);
  const [year, month] = base.split("-").map(Number);
  const run = /^\d+$/.test(typed) && typed.length >= 4 ? [typed.slice(0, 2), typed.slice(2, 4), typed.slice(4)].filter(Boolean) : typed.split(/[\s./-]+/);
  if (!run.length || run.length > 3 || !run.every((part) => /^\d+$/.test(part))) return null;
  const [d, m, y] = run.map(Number);
  if (m === undefined) return iso(year, month, d);
  if (y !== undefined) return iso(y < 100 ? 2000 + y : y, m, d);
  const first = month >= 4 ? year : year - 1;
  return iso(m >= 4 ? first : first + 1, m, d);
}
const shown = (day) => (day ? day.split("-").reverse().join("-") : "");

function dateInput(given, kept) {
  const base = () => state.date || state.me.today;
  const input = el("input", { value: shown(given), autocomplete: "off", placeholder: "dd-mm-yyyy", "data-date": "" });
  const settle = () => {
    const day = input.value.trim() && parseDay(input.value, base());
    input.setCustomValidity(input.value.trim() && !day ? "Write a date such as 5, 5-4 or 5-4-2026" : "");
    if (day) input.value = shown(day);
    // The next entry starts on the same day.
    if (day && kept) state.date = day;
  };
  input.addEventListener("blur", settle);
  const calendar = el("input", { type: "date", tabIndex: -1, "aria-hidden": "true", onchange: () => { input.value = shown(calendar.value); settle(); input.focus(); } });
  const button = el("button", { type: "button", tabIndex: -1, "aria-label": "Choose a day", onclick: () => { calendar.value = parseDay(input.value, base()) || base(); calendar.showPicker?.(); } }, "▾");
  return { input, more: [button, calendar], value: () => (input.value.trim() ? parseDay(input.value, base()) || input.value.trim() : undefined), settle };
}

// A form and what it answers. Each field gives { node, value() }.

function draw(field, given) {
  const id = "f" + ++counter;
  const label = el("label", { htmlFor: id }, field.label + (field.required ? " *" : ""));
  // Lines have their own headings, so the way to type them on one line is no help.
  const said = field.type === "rows" || field.help.startsWith("Ledger=amount to") || field.help.toLowerCase() === field.label.toLowerCase() ? "" : field.help;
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
      const input = el("input", { type: "checkbox", id, checked: given === "true" || given === true, ...described });
      return { node: el("div", { class: "field flag" }, input, label, help), value: () => input.checked || undefined };
    }
    case "choice":
      return plain(el("select", {}, field.required ? null : el("option", { value: "" }, ""),
        field.choices.map((choice) => el("option", { value: choice, selected: choice === String(given ?? "").toLowerCase() || choice === given }, capital(choice)))));
    case "date": {
      const date = dateInput(given, field.name === "date");
      const drawn = plain(date.input, ...date.more);
      drawn.node.classList.add("day");
      return { ...drawn, value: date.value, settle: date.settle };
    }
    case "secret":
      return plain(el("input", { type: "password", autocomplete: "new-password" }));
    case "file": {
      const input = el("input", { type: "file" });
      if (state.dropped) input.files = state.dropped;
      state.dropped = null;
      return { ...plain(input), value: () => undefined, file: () => input.files[0] };
    }
    case "name": {
      const told = el("small", { class: "told", role: "status" });
      return plain(...nameInput(field.source, given, (known) => (told.textContent = known?.text || "")), told);
    }
    case "pairs":
    case "rows":
      return lines(field, label, help, given);
    default:
      return plain(el("input", { value: given || "", autocomplete: "off", inputMode: field.type === "amount" ? "decimal" : field.type === "number" ? "numeric" : "text" }));
  }
}

function lines(field, label, help, start) {
  const rows = [];
  // Many columns are too wide for the page, so the rare ones wait.
  const rare = field.keys.length > 6 ? field.keys.slice(3) : [];
  const hide = (key) => (rare.includes(key) ? "rare" : "");
  const told = el("small", { class: "told", role: "status" });
  const body = el("tbody");
  const add = () => {
    const [name] = nameInput(field.source, rows.length || Array.isArray(start) ? "" : start, (known) => {
      told.textContent = known ? name.value + ": " + known.text : "";
      const rate = cells[field.keys.indexOf("rate")];
      if (known?.rate && rate && !rate.value) rate.value = known.rate;
    });
    name.setAttribute("aria-label", "Name");
    const cells = field.keys.map((key) => el("input", { "aria-label": capital(key), autocomplete: "off", size: 8 }));
    const row = { name, cells };
    const node = el("tr", {}, el("td", {}, name), cells.map((cell, at) => el("td", { class: hide(field.keys[at]) }, cell)),
      el("td", {}, el("button", {
        type: "button",
        tabIndex: -1,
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
  const filled = Array.isArray(start) ? start : [];
  if (filled.length) start = null;
  for (const one of filled) {
    add();
    const row = rows.at(-1);
    const [name, cells] = typeof one === "string" ? [one.replace(/=[^=]*$/, ""), [one.split("=").at(-1)]] : [one.item ?? one.ledger ?? one.head, field.keys.map((key) => one[key] ?? "")];
    row.name.value = name;
    row.cells.forEach((cell, at) => (cell.value = cells[at] ?? ""));
    if (rare.some((key) => typeof one === "object" && one[key] && !(key === "godown" && one[key] === "Main"))) state.wide = true;
  }
  add();
  const full = () => rows.filter((row) => [row.name, ...row.cells].some((input) => input.value.trim()));
  const first = field.source === "PayHead" ? "head" : "item";
  if (start) add();
  const table = el("table", { class: rare.length && !state.wide ? "narrow" : "" },
    el("thead", {}, el("tr", {}, el("th", {}, "Name"), field.keys.map((key) => el("th", { class: hide(key) }, capital(key))), el("th"))), body);
  const wider = rare.length ? el("button", { type: "button", tabIndex: -1, class: "link", onclick: () => {
    state.wide = !state.wide;
    table.classList.toggle("narrow", !state.wide);
    wider.textContent = state.wide ? "Fewer columns" : "More columns: " + rare.map(capital).join(", ").toLowerCase();
  } }, state.wide ? "Fewer columns" : "More columns: " + rare.map(capital).join(", ").toLowerCase()) : null;
  const number = (text) => Number(text.replaceAll(",", "")) || 0;
  return {
    rows,
    sum: () => rows.reduce((sum, row) => sum + number(row.cells[0].value), 0),
    node: el("div", { class: "field wide" }, el("label", {}, label.textContent), el("div", { class: "lines" }, table), told, wider, help),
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
const DAILY = new Set(["date", "line", "party", "debit", "credit", "amount", "bank", "oldest", "narration", "item", "qty", "rate", "name", "under", "unit", "opening", "gstin", "state", "file", "create-supplier", "reason", "voucher", "out", "in", "from", "to"]);

function links(value) {
  if (!value?.voucher) return [];
  return [el("div", { class: "tools" },
    el("button", { onclick: () => open("voucher show", { voucher: value.voucher }) }, "Open the voucher"),
    el("button", { onclick: () => open("voucher print", { voucher: value.voucher }) }, "Print it"))];
}

function screen(main, form, given, shown = [], done = null, saved = {}) {
  const parts = form.fields.map((field) => ({ field, ...draw(field, saved[field.name] ?? given.get(field.name) ?? (form.writes ? usual(form, field, given) : undefined)) }));
  // What the menu or the voucher settled needs no box.
  for (const part of parts) {
    const { name } = part.field;
    if ((given.has("title") && ["kind", "type"].includes(name) && given.has(name)) || (saved[name] && ["invoice", "voucher"].includes(name))) part.node.hidden = true;
  }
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
  let busy = false;
  const work = async (rehearse) => {
    // A second Enter must not save the entry twice.
    if (busy) return;
    busy = true;
    result.classList.add("wait");
    const at = location.hash;
    try {
      clearTimeout(waiting);
      const [args, files] = await collect();
      const answer = await run(form.name, args, { files, dry_run: rehearse });
      if (location.hash !== at) return;
      result.replaceChildren(...show(form, answer, { args, files }));
      if (!form.writes) result.querySelector(".tools input[type=search], .tools button")?.focus({ preventScroll: true });
      if (form.writes) {
        const message = answer.value?.message || "Done";
        result.prepend(said(rehearse ? "This would work: " + message : message));
        if (!rehearse) {
          state.names.clear();
          state.dirty = false;
          toast(message);
          if (done) return done(args);
          if (args.date) state.date = args.date;
          remember(form, args);
          const changed = args.voucher || answer.value?.voucher;
          if (form.name.endsWith(" delete")) return go("Dashboard");
          if (form.name.endsWith(" update") && changed) return open("voucher show", { voucher: changed });
          // An empty form for the next one, so that nothing is saved twice.
          const next = new URLSearchParams(given);
          for (const name of ["voucher", "invoice", "order", "note"]) next.delete(name);
          if (args.date) next.set("date", args.date);
          if (args.bank) next.set("bank", args.bank);
          screen(main, form, next, [...result.childNodes, ...links(answer.value)]);
        }
      }
    } catch (error) {
      toast("");
      if (state.me) result.replaceChildren(said(error.message, true));
      result.scrollIntoView({ block: "nearest" });
    } finally {
      busy = false;
      result.classList.remove("wait");
    }
  };
  // Options keep out of the way until they are wanted.
  const short = parts.length <= 8 && form.writes;
  const first = parts.filter((p) => short || p.field.required || (form.writes ? DAILY.has(p.field.name) || (p.field.name === "supplier-number" && given.get("kind") === "purchase") : ["from", "to", "as-of", "month"].includes(p.field.name)));
  const others = parts.filter((p) => !first.includes(p));
  const total = el("div", { class: "total", role: "status" });
  const side = (name) => parts.find((p) => p.field.name === name && p.sum);
  const [debit, credit] = [side("debit"), side("credit")];
  let waiting;
  // What the entry comes to, before it is saved.
  const tally = () => {
    if (debit && credit) {
      const [a, b] = [debit.sum(), credit.sum()];
      const left = Math.round((a - b) * 100) / 100;
      total.textContent = a || b ? "Debit " + rupees(a.toFixed(2)) + ", credit " + rupees(b.toFixed(2)) + (left ? ". " + rupees(Math.abs(left).toFixed(2)) + " more to " + (left > 0 ? "credit" : "debit") : "") : "";
      return;
    }
    if (!TOTALLED.has(form.name)) return;
    clearTimeout(waiting);
    waiting = setTimeout(async () => {
      const line = parts.find((p) => p.field.name === "line");
      if (!fields.isConnected || !line.value() || !parts.every((p) => !p.field.required || p.value() !== undefined)) return (total.textContent = "");
      if (line.rows.some((row) => row.name.value.trim() && !row.cells[0].value.trim())) return undefined;
      const mine = waiting;
      try {
        const answer = await run(form.name, (await collect())[0], { dry_run: true });
        if (mine === waiting && answer.value?.total) total.textContent = "Total " + rupees(answer.value.total);
      } catch (error) {
        if (mine === waiting) total.textContent = error.message;
      }
      return undefined;
    }, 450);
  };
  // The last amount of a voucher is what makes both sides equal.
  const fill = (input) => {
    for (const [own, other] of [[debit, credit], [credit, debit]]) {
      const row = own?.rows.find((one) => one.cells[0] === input);
      const left = row && other ? other.sum() - own.sum() : 0;
      if (left > 0.004 && row.name.value.trim() && !input.value) {
        input.value = left.toFixed(2);
        input.dispatchEvent(new Event("input", { bubbles: true }));
        input.select();
      }
    }
  };
  const fields = el("form", {
    class: "fields panel",
    onsubmit: (event) => {
      event.preventDefault();
      closePicker();
      work(false);
    },
    oninput: () => {
      if (!form.writes) return;
      if (!done) state.dirty = true;
      tally();
    },
    onfocusin: (event) => fill(event.target),
    onkeydown: (event) => {
      const save = (event.ctrlKey || event.metaKey) && (event.key === "Enter" || event.key.toLowerCase() === "s");
      if (save) {
        event.preventDefault();
        for (const part of parts) part.settle?.();
        return fields.requestSubmit();
      }
      if (event.key !== "Enter" || !form.writes || event.target.matches("button, summary, input[type=file]")) return undefined;
      event.preventDefault();
      event.target.blur();
      if (event.target.checkValidity()) return next(event.target);
      event.target.focus();
      return event.target.reportValidity();
    },
  },
  first.map((p) => p.node),
  others.length ? el("details", { class: "more", open: others.some((p) => given.has(p.field.name)) },
    el("summary", {}, "More options"), el("div", {}, others.map((p) => p.node))) : null,
  total,
  el("div", { class: "actions" },
    el("button", { class: "primary", title: form.writes ? "Ctrl Enter" : "" }, form.name.endsWith(" delete") ? "Delete" : form.name.endsWith(" reverse") ? "Reverse" : form.writes ? "Save" : "Show"),
    form.writes ? el("button", { type: "button", onclick: () => fields.reportValidity() && work(true) }, "Try first") : null,
    form.writes ? el("span", { class: "keys" }, "Enter goes on, Ctrl Enter saves" + (parts.some((p) => p.field.name === "date") ? ", F2 changes the date" : "")) : null));
  main.replaceChildren(
    done ? "" : el("div", { class: "crumb" }, el("button", { class: "link", onclick: () => history.back() }, "← Back")),
    el("h1", {}, given.get("title") || form.title), el("p", { class: "about" }, form.about.includes(" --") ? "" : form.about), fields, result);
  const complete = parts.every((p) => !p.field.required || p.value() !== undefined);
  if (!form.writes && complete) work(false);
  else {
    // What is likely right already is passed by. F2 goes back to the date.
    const start = first.find((p) => !p.node.hidden && p.value() === undefined && !["date", "number", "narration"].includes(p.field.name));
    (start?.node || fields).querySelector("input:not([type=date]), select")?.focus();
  }
}

// Entries whose total is worked out while they are typed.
const TOTALLED = new Set(["invoice create", "pos sale", "invoice return"]);

// The day and the bank of the entry before are the likely ones for the next.
function usual(form, field, given) {
  if (field.type === "date" && field.name === "date") return state.date;
  if (field.name === "bank") return state.bank;
  if (field.name === "oldest" && /^party (receive|pay)$/.test(form.name)) return "true";
  if (form.name === "voucher post" && MONEY_SIDE[(given.get("type") || "").toLowerCase()] === field.name) return state.bank;
  return undefined;
}
const MONEY_SIDE = { payment: "credit", receipt: "debit" };
function remember(form, args) {
  const side = form.name === "voucher post" ? args[MONEY_SIDE[(args.type || "").toLowerCase()]] : null;
  state.bank = args.bank || (side ? side[0].split("=")[0] : state.bank);
}

// A saved voucher or invoice, filled in to be corrected.
async function change(main, given) {
  main.replaceChildren(el("p", { class: "about" }, "Loading…"));
  const at = location.hash;
  try {
    const saved = await ask("/api/saved?" + new URLSearchParams({ company: "#" + state.company.id, voucher: given.get("voucher") }));
    if (location.hash === at) screen(main, state.forms.get(saved.command), given, [], null, saved.args);
  } catch (error) {
    if (state.me && location.hash === at) main.replaceChildren(el("h1", {}, "Change a voucher"), said(error.message, true));
  }
}

// What is about to be deleted.
async function about(main, voucher) {
  const form = state.forms.get("voucher show");
  const answer = await run(form.name, { voucher }).catch(() => null);
  if (answer && /voucher(%20|\+)delete/.test(location.hash)) main.append(...show(form, answer, {}).filter((node) => !node.classList.contains("tools")));
}

const VOUCHER = [["Change", "voucher update"], ["Print", "voucher print"], ["Reverse", "voucher reverse"], ["Delete", "voucher delete"], ["Copy", "voucher copy"], ["Attach a file", "attachment add"]];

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
  for (const text of answer.value?.check || []) more.push(said(text, true));
  if (["voucher show", "invoice show"].includes(form.name)) {
    const id = answer.value?.voucher || answer.value?.id;
    state.near = answer.value;
    more.push(el("div", { class: "tools" }, VOUCHER.filter(([, command]) => state.forms.has(command)).map(([title, command]) =>
      el("button", { onclick: () => open(command, { voucher: id }) }, title))));
  }
  const tables = [];
  for (const [key, value] of Object.entries(answer.value || {})) {
    if (value === null || value === "" || ["link", "check", "previous", "next"].includes(key) || (key === "message" && form.writes)) continue;
    if (Array.isArray(value) && value.length && typeof value[0] === "object") {
      const keys = [...new Set(value.flatMap(Object.keys))].filter((name) => value.some((row) => words(row[name]) !== ""));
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
    onkeydown: (event) => {
      if (event.key !== "ArrowDown" && event.key !== "Enter") return;
      event.preventDefault();
      [...document.querySelectorAll("#main .sheet tr.leads")].find((row) => !row.hidden)?.focus();
    },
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
    return { class: ("leads " + row.style).trim(), tabIndex: 0, onclick: to, onkeydown: (event) => {
      if (event.key === "Enter") return to();
      const step = { ArrowDown: "nextElementSibling", ArrowUp: "previousElementSibling" }[event.key];
      if (!step) return undefined;
      event.preventDefault();
      let node = event.currentTarget[step];
      while (node && (node.hidden || !node.classList.contains("leads"))) node = node[step];
      if (!node && event.key === "ArrowUp") document.querySelector("#main .tools input[type=search]")?.focus();
      return node?.focus();
    } };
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
  // The keys of Tally for the vouchers.
  const plainKey = !event.ctrlKey && !event.altKey && !event.metaKey && !event.shiftKey;
  if (state.me && state.company && plainKey && !document.querySelector("dialog")) {
    const entry = KEYS[event.key];
    const leaving = entry || (event.key === "Escape" && location.hash.startsWith("#run/"));
    if (entry) event.preventDefault();
    if (leaving && state.dirty && state.leaving !== event.key) {
      state.leaving = event.key;
      toast("This entry is not saved. Press " + (entry ? event.key : "Esc") + " again to leave it");
    } else if (leaving) {
      state.leaving = null;
      state.dirty = false;
      if (entry) open(entry[1], { ...entry[2], title: entry[0] });
      else history.back();
    } else if (["PageUp", "PageDown"].includes(event.key) && /^#run\/voucher(%20|\+)show/.test(location.hash)) {
      const to = event.key === "PageUp" ? state.near?.previous : state.near?.next;
      event.preventDefault();
      if (to) open("voucher show", { voucher: to });
      else toast("There is no " + (event.key === "PageUp" ? "earlier" : "later") + " voucher");
    } else if (event.key === "F2") {
      event.preventDefault();
      const date = document.querySelector("form.fields input[data-date]");
      date?.focus();
      date?.select();
    } else {
      state.leaving = null;
    }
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
