// kru in the browser, with the TUI's keys, in two views: a sidebar and a list
// for tablets and computers, and one pane at a time with tabs for phones.
//
// The page holds only view state (what is focused, selected or open). It
// draws `data`, the server's description of the store, and sends changes to
// the server, which answers with the new `data`.

const $ = (id) => document.getElementById(id);

/** What the server last sent; see `state` in web/api.rs. */
let data = null;

const view = {
  /** "buckets", "tasks" or "done". The phone view shows only this pane. */
  focus: "tasks",
  /** The tasks pane shows tasks due today from every bucket. */
  today: false,
  /** The bucket shown in the tasks pane, by id. */
  bucket: null,
  /** Words that the task panes search every bucket for, or null. */
  search: null,
  /** The highlighted task of each pane, by id. */
  cursor: { tasks: null, done: null },
  /** Ids of the selected tasks, or null when not selecting. */
  selected: null,
  /** Where a Shift selection started, by id. */
  anchor: null,
};

// --- Drawing helpers

/** An element. `on…` props are listeners, others attributes or properties. */
function h(tag, props = {}, ...children) {
  const element = document.createElement(tag);
  for (const [name, value] of Object.entries(props)) {
    if (value === undefined || value === null || value === false) continue;
    if (name.startsWith("on")) element.addEventListener(name.slice(2), value);
    else if (name in element && name !== "list") element[name] = value;
    else element.setAttribute(name, value === true ? "" : value);
  }
  element.append(...children.filter((child) => child !== null && child !== undefined));
  return element;
}

const button = (text, onclick, props = {}) => h("button", { type: "button", onclick, ...props }, text);

/** One of the pictures at the top of index.html. */
function icon(name, className = "") {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("class", `icon ${className}`);
  svg.setAttribute("aria-hidden", "true");
  const use = document.createElementNS("http://www.w3.org/2000/svg", "use");
  use.setAttribute("href", `#i-${name}`);
  svg.append(use);
  return svg;
}

/** A button with only a picture; its label shows as a tooltip. */
const iconButton = (name, label, onclick, { className = "", ...props } = {}) => h("button", {
  type: "button", onclick, title: label, ariaLabel: label, className: `quiet square ${className}`, ...props,
}, icon(name));

const tick = (on, className = "") => h("span", { className: `tick ${className}${on ? " on" : ""}` }, icon("check"));

// --- The two views

/** Phones, also held sideways. */
const phoneSized = matchMedia("(max-width: 699px), (max-height: 480px) and (pointer: coarse)");
const isPhone = () => phoneSized.matches;

function chooseView() {
  document.documentElement.classList.toggle("phone", isPhone());
  document.documentElement.classList.toggle("wide", !isPhone());
  draw();
}

phoneSized.addEventListener("change", chooseView);

// --- Talking to the server

class SignedOut extends Error {}

/** Counts changes, so an answer to an older question can't undo a newer one. */
let changes = 0;

async function request(path, body) {
  const options = body === undefined ? {} : {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  };
  let response;
  try {
    response = await fetch(path, { ...options, signal: AbortSignal.timeout(20_000) });
  } catch {
    throw new Error("Can't reach kru. Is the computer awake and on Tailscale?");
  }
  const answer = await response.json().catch(() => ({}));
  if (response.status === 401 && path !== "/api/sign-in") {
    showSignIn();
    throw new SignedOut("Signed out");
  }
  if (!response.ok) throw new Error(answer.error ?? `The server answered ${response.status}`);
  return answer;
}

/**
 * Performs an action and shows the result, with a button to undo it if that
 * is possible. Throws if it fails.
 */
async function act(action, body = {}) {
  changes += 1;
  const answer = await request(`/api/${action}`, body);
  changes += 1;
  show(answer);
  say(answer.message, { undo: answer.change && (() => change({ op: "undo", change: answer.change })) });
}

/** Like `act("do", …)`, but shows a failure in the footer. */
async function change(op) {
  try {
    await act("do", op);
    return true;
  } catch (err) {
    sayError(err);
    return false;
  }
}

const quietly = (action, body) => act(action, body).catch(sayError);

let unreachable = false;

/** Asks for the current state, e.g. after a change made elsewhere. */
async function refresh() {
  const before = changes;
  try {
    const answer = await request("/api/state");
    if (unreachable) say("");
    unreachable = false;
    if (changes === before) show(answer);
  } catch (err) {
    if (err instanceof SignedOut) return;
    unreachable = true;
    sayError(err);
  }
}

let timer = null;

/** Refreshes every few seconds while the page is visible. */
function poll() {
  clearTimeout(timer);
  if (document.hidden || $("app").hidden) return;
  timer = setTimeout(async () => {
    await refresh();
    poll();
  }, data?.sync.running ? 1000 : 4000);
}

document.addEventListener("visibilitychange", async () => {
  if (document.hidden || $("app").hidden) return;
  await refresh();
  poll();
});

// --- Signing in

function showSignIn() {
  data = null;
  document.querySelectorAll("dialog").forEach((dialog) => dialog.remove());
  view.search = view.selected = view.anchor = null;
  for (const part of document.querySelectorAll("#app :is(.head, .scroll, .account), #tabs, #message")) part.replaceChildren();
  $("search").value = $("new-task").value = "";
  $("app").hidden = true;
  $("sign-in").hidden = false;
  $("password").focus();
}

$("sign-in").addEventListener("submit", async (event) => {
  event.preventDefault();
  const submit = event.submitter ?? $("sign-in").querySelector("button");
  $("sign-in-error").textContent = "";
  submit.disabled = true;
  try {
    await request("/api/sign-in", { password: $("password").value });
    $("password").value = "";
    await start();
  } catch (err) {
    $("sign-in-error").textContent = err.message;
    $("password").select();
  }
  submit.disabled = false;
});

async function signOut() {
  await request("/api/sign-out", {}).catch(sayError);
  await refresh();
}

// --- Messages

let messageTimer = null;

function say(text, { error = false, undo } = {}) {
  clearTimeout(messageTimer);
  const box = $("message");
  box.className = error ? "error" : "";
  if (!text) return box.replaceChildren();
  box.replaceChildren(
    h("span", {}, text),
    ...(undo ? [button("Undo", () => { say(""); undo(); })] : []),
  );
  if (!error) messageTimer = setTimeout(() => say(""), 8000);
}

function sayError(err) {
  if (!(err instanceof SignedOut)) say(err.message, { error: true });
}

// --- What is on screen

const bucketById = (id) => data.buckets.find((bucket) => bucket.id === id);
const taskById = (id) => [...data.open, ...data.done].find((task) => task.id === id);
const field = (task, key) => task.fields.find((f) => f.key === key);

const subtasksOf = (task) => [...data.open, ...data.done].filter((other) => other.parent === task.id)
  .sort((a, b) => a.num - b.num);

/** Whether a task has every word searched for, like `Entry::matches`. */
function matches(task) {
  const text = `${task.description}\n${field(task, "ctx").short}`.toLowerCase();
  return view.search.toLowerCase().split(/\s+/).every((word) => text.includes(word));
}

/** The tasks listed in a pane. */
function tasksIn(pane) {
  if (view.search) return nest(data[pane === "done" ? "done" : "open"].filter(matches));
  if (pane === "done") return nest(data.done);
  if (view.today) return nest(data.open.filter((task) => task.today));
  return nest(data.open.filter((task) => task.bucket === view.bucket));
}

/** Puts subtasks right after their parent, if that is listed too. */
function nest(tasks) {
  const listed = new Set(ids(tasks));
  return tasks.filter((task) => !listed.has(task.parent))
    .flatMap((task) => [task, ...tasks.filter((other) => other.parent === task.id)]);
}

const shownTasks = () => (view.focus === "buckets" ? [] : tasksIn(view.focus));

/** The highlighted task of the focused pane. */
const currentTask = () => shownTasks().find((task) => task.id === view.cursor[view.focus]);

/** Takes in a new state, and redraws if anything changed. */
function show(next) {
  const { message, change: made, ...state } = next;
  const wasSyncing = data?.sync.running;
  const positions = data && Object.fromEntries(["tasks", "done"].map((pane) =>
    [pane, tasksIn(pane).findIndex((task) => task.id === view.cursor[pane])]));
  const same = JSON.stringify(state) === JSON.stringify(data);
  data = state;
  if (same) return;

  if (!bucketById(view.bucket)) {
    view.bucket = (data.buckets.find((bucket) => bucket.active) ?? data.buckets[0])?.id ?? null;
  }
  // A highlighted task that is gone hands over to the one that took its place.
  for (const pane of ["tasks", "done"]) {
    const tasks = tasksIn(pane);
    if (!tasks.some((task) => task.id === view.cursor[pane])) {
      const at = Math.max(positions?.[pane] ?? 0, 0);
      view.cursor[pane] = (tasks[at] ?? tasks.at(-1))?.id ?? null;
    }
  }
  if (view.selected) {
    const shown = new Set(shownTasks().map((task) => task.id));
    view.selected = new Set([...view.selected].filter((id) => shown.has(id)));
  }
  draw();
  redrawDialog?.();
  if (wasSyncing && !data.sync.running && data.sync.message) {
    say(data.sync.message, { error: data.sync.failed });
  }
}

/** Shows a pane. Choosing what it shows ends a search. */
function go(focus, { today, bucket, search } = {}) {
  if (search === undefined && today === undefined && bucket === undefined) search = view.search;
  Object.assign(view, {
    focus, today: today ?? view.today, bucket: bucket ?? view.bucket, search: search || null,
    selected: null, anchor: null,
  });
  const tasks = tasksIn("tasks");
  if (!tasks.some((task) => task.id === view.cursor.tasks)) view.cursor.tasks = tasks[0]?.id ?? null;
  draw();
}

function draw() {
  if (!data) return;
  // The list the wide view shows next to the buckets.
  const main = view.focus === "done" ? "done" : "tasks";
  const adding = !view.selected && !view.search && data.buckets.length > 0;
  $("app").dataset.main = main;
  $("app").classList.toggle("adding", adding);
  $("float").classList.toggle("adding", adding && view.focus === "tasks");
  const bucket = bucketById(view.bucket);
  $("new-task").placeholder = `Add a task to ${bucket?.name ?? ""}${view.today ? ", due today" : ""}`;
  if (document.activeElement !== $("search")) $("search").value = view.search ?? "";
  drawBuckets();
  drawTasks();
  drawDone();
  drawTabs();
  for (const pane of document.querySelectorAll(".pane")) {
    pane.classList.toggle("focused", pane.id === view.focus);
  }
}

/** Replaces a pane's heading and list, keeping its scroll position. */
function fill(pane, head, list) {
  const scroll = pane.querySelector(".scroll");
  const top = scroll.scrollTop;
  const shown = pane.dataset.shown;
  pane.dataset.shown = pane.id === "tasks" ? (view.search ?? (view.today ? "today" : view.bucket)) : pane.id;
  pane.querySelector(".head").replaceChildren(...head.filter(Boolean));
  scroll.replaceChildren(...list.filter(Boolean));
  scroll.scrollTop = shown === pane.dataset.shown ? top : 0;
}

/** A line in the list of buckets. */
const bucketRow = (picture, name, count, current, onclick, ...extra) =>
  h("div", { className: `row bucket${current ? " current" : ""}` },
    h("button", { type: "button", className: "open", onclick, "aria-current": current ? "true" : null },
      icon(picture), h("span", { className: "name" }, name), ...extra.filter((part) => part?.tagName !== "BUTTON"),
      h("span", { className: "count" }, count ? String(count) : "")),
    ...extra.filter((part) => part?.tagName === "BUTTON"));

const dueToday = () => data.open.filter((task) => task.today).length;

function drawBuckets() {
  const listing = view.focus !== "done" && !view.search;
  const buckets = data.buckets.map((bucket) => {
    const current = listing && !view.today && bucket.id === view.bucket;
    const row = bucketRow("buckets", bucket.name, bucket.open, current,
      () => go("tasks", { today: false, bucket: bucket.id }),
      bucket.private ? icon("lock", "private") : null,
      bucket.active ? h("span", { className: "active", title: "Active bucket", role: "img", ariaLabel: "active" }) : null,
      iconButton("more", `Actions for ${bucket.name}`, () => bucketMenu(bucket), { className: "more" }));
    row.classList.toggle("cursor", current);
    return row;
  });
  if (!buckets.length) buckets.push(h("p", { className: "empty" }, "No buckets yet. Add one to start."));

  const { sync } = data;
  const status = !sync.set_up ? "Sync isn't set up on the computer (kru sync init)"
    : sync.running ? "Syncing…" : sync.message ?? "Sync is on";
  const statusLine = h("p", { className: sync.failed ? "error" : "muted", title: status }, status);
  const locked = data.locked
    ? h("p", { className: "muted" }, `${data.locked} private bucket${data.locked === 1 ? "" : "s"} locked`) : null;
  const options = [
    sync.set_up ? ["sync", "Sync now", () => quietly("sync"), { disabled: sync.running }] : null,
    data.undo ? ["undo", "Undo the last change", undoLast] : null,
    data.locked ? ["unlock", "Unlock private buckets", unlock] : null,
    data.buckets.some((bucket) => bucket.private) ? ["lock", "Lock private buckets", lock] : null,
    isPhone() ? null : ["keys", "Keyboard shortcuts", showKeys],
    ["leave", "Sign out", signOut],
  ].filter(Boolean);

  if (isPhone()) {
    fill($("buckets"),
      [h("h2", {}, "Buckets"), h("span", { className: "space" }), iconButton("plus", "Add a bucket", addBucket)],
      [...buckets, h("div", { className: "options" }, statusLine, locked ?? "",
        h("div", {}, ...options.map(([picture, label, run, props]) =>
          h("button", { type: "button", onclick: run, ...props }, icon(picture), label))))]);
    return;
  }
  fill($("buckets"),
    [h("h1", { className: "brand" }, "kru", h("span", { lang: "sa" }, "कृ"))],
    [
      bucketRow("today", "Today", dueToday(), listing && view.today, () => go("tasks", { today: true })),
      bucketRow("done", "Done", 0, view.focus === "done" && !view.search, () => go("done", { search: "" })),
      h("div", { className: "title" }, h("h2", { className: "label" }, "Buckets"), iconButton("plus", "Add a bucket", addBucket)),
      ...buckets,
    ]);
  $("buckets").querySelector(".account").replaceChildren(statusLine, locked ?? "",
    h("div", {}, ...options.map(([picture, label, run, props]) => iconButton(picture, label, run, props))));
}

function drawTasks() {
  const tasks = tasksIn("tasks");
  if (view.search) return drawFound("tasks", tasks);
  const bucket = bucketById(view.bucket);
  const title = view.today ? "Today" : bucket?.name ?? "Tasks";
  const empty = view.today ? "Nothing due today or overdue."
    : bucket ? "No open tasks here." : "Add a bucket first.";
  drawPane("tasks", title, tasks, view.today, empty);
}

function drawDone() {
  const tasks = tasksIn("done");
  if (view.search) return drawFound("done", tasks);
  drawPane("done", "Done", tasks, true, "Nothing done yet.");
}

/** What a search found, with a switch between open and done tasks. */
function drawFound(pane, tasks) {
  const option = (name, label) => button(`${label} ${tasksIn(name).length}`, () => go(name), { ariaPressed: String(name === pane) });
  drawPane(pane, `“${view.search}”`, tasks, true, `No ${pane === "done" ? "done" : "open"} task matches “${view.search}”.`,
    h("div", { className: "switch" }, option("tasks", "Open"), option("done", "Done")),
    iconButton("close", "End the search", endSearch));
}

const isPlain = (f) => f.kind === "choice" && f.short === f.options[0];

function drawPane(name, title, tasks, withBucket, empty, ...found) {
  const selecting = view.selected && view.focus === name;
  const startSelecting = () => {
    Object.assign(view, { focus: name, selected: new Set(), anchor: null });
    draw();
  };
  const head = selecting ? selectionHead() : [
    h("h2", { title }, title),
    found.length ? null : h("span", { className: "count" }, String(tasks.length)),
    h("span", { className: "space" }),
    ...found,
    isPhone() && !found.length ? iconButton("search", "Search", searchTasks) : null,
    !tasks.length ? null : isPhone() ? iconButton("select", "Select tasks", startSelecting)
      : h("button", { type: "button", className: "quiet", title: "Select tasks", ariaLabel: "Select tasks", onclick: startSelecting },
        icon("select"), h("span", { className: "label" }, "Select")),
  ];
  if (!tasks.length) return fill($(name), head, [h("p", { className: "empty" }, empty)]);

  const listed = new Set(ids(tasks));
  // Only details that say something: not that a task is still to do, or that
  // its priority is the lowest.
  const says = (f) => f.listed && f.short !== "" && !isPlain(f);
  const columns = tasks[0].fields.map((f) => f.key).filter((key) => tasks.some((task) => says(field(task, key))));
  const cells = (task) => [
    ...(withBucket ? [h("span", { className: "cell muted" }, bucketById(task.bucket)?.name ?? "")] : []),
    ...columns.map((key) => {
      const f = field(task, key);
      if (!says(f)) return h("span", { className: "cell" });
      return h("span", { className: `cell ${f.kind} tone-${f.tone}`, title: `${f.label}: ${f.short}` },
        key === "repeat" ? icon("repeat") : null, f.kind === "time" ? friendlyTime(f.short) : f.short);
    }),
  ];
  const rows = h("div", { className: "rows" },
    ...tasks.map((task) => taskRow(name, task, cells(task), selecting, listed.has(task.parent))));
  rows.style.setProperty("--columns", "auto ".repeat(columns.length + (withBucket ? 1 : 0)));
  fill($(name), head, [rows]);
}

/** "Fri 2027-01-01 17:00" as "Fri 17:00", "Tomorrow", "1 Mar" and the like. */
function friendlyTime(text) {
  const found = text.match(/(\d{4})-(\d\d)-(\d\d)(?: (\d\d:\d\d))?$/);
  if (!found) return text;
  const [year, month, day] = found.slice(1, 4).map(Number);
  const now = new Date();
  const days = Math.round((Date.UTC(year, month - 1, day) - Date.UTC(now.getFullYear(), now.getMonth(), now.getDate())) / 86_400_000);
  const format = (options) => new Date(year, month - 1, day).toLocaleDateString(undefined, options);
  const date = { "-1": "Yesterday", 0: "Today", 1: "Tomorrow" }[days]
    ?? (days > 1 && days < 7 ? format({ weekday: "short" })
      : format({ day: "numeric", month: "short", year: year === now.getFullYear() || Math.abs(days) < 180 ? undefined : "numeric" }));
  return found[4] ? `${date} ${found[4]}` : date;
}

function taskRow(pane, task, cells, selecting, nested) {
  const selected = selecting && view.selected.has(task.id);
  const pick = () => {
    view.selected.has(task.id) ? view.selected.delete(task.id) : view.selected.add(task.id);
    draw();
  };
  const parent = taskById(task.parent);
  const subtasks = subtasksOf(task);
  const priority = field(task, "priority");
  const extra = (...parts) => h("span", { className: "extra" }, ...parts);
  const classes = ["row", nested && "nested", task.done && "is-done", selected && "selected", view.cursor[pane] === task.id && "cursor"];
  return h("div", { className: classes.filter(Boolean).join(" ") },
    h("button", {
      type: "button",
      className: "check",
      ariaLabel: selecting ? `Select ${task.description}` : task.done ? `Reopen ${task.description}` : `Mark ${task.description} done`,
      ariaPressed: selecting ? String(selected) : undefined,
      onclick: selecting ? pick : () => toggleDone([task]),
    }, selecting ? tick(selected, "box") : tick(task.done, task.done || isPlain(priority) ? "" : `tone-${priority.tone}`)),
    h("button", {
      type: "button",
      className: "open",
      onclick: selecting ? pick : () => {
        view.focus = pane;
        view.cursor[pane] = task.id;
        draw();
        openTask(task);
      },
    }, h("span", { className: "description" },
      h("span", { className: "num" }, String(task.num)),
      h("span", { className: "text" }, task.description),
      subtasks.length ? extra(icon("done"), ` ${progress(subtasks)}`) : null,
      parent && !nested ? extra(`in ${parent.description}`) : null,
      task.notes ? extra(icon("notes")) : null), ...cells),
    // In the today view, one tap puts a task off.
    pane === "tasks" && view.today && !selecting && !view.search
      ? iconButton("snooze", "Snooze to tomorrow", () => snoozeTasks([task]), { className: "later" })
      : null);
}

const progress = (subtasks) => `${subtasks.filter((task) => task.done).length}/${subtasks.length}`;

/** What can be done with the selected tasks: icon, label, action, props. */
function selectionActions() {
  const tasks = selectedTasks();
  const none = !tasks.length;
  const reopen = !none && tasks.every((task) => task.done);
  return [
    ["done", reopen ? "Reopen" : "Done", () => toggleDone(tasks), { disabled: none }],
    ["flag", "Priority", () => cyclePriority(tasks), { disabled: none }],
    ["snooze", "Snooze", () => pickSnooze(tasks), { disabled: none || tasks.some((task) => task.done) }],
    ["move", "Move", () => moveTasks(tasks), { disabled: none }],
    ["trash", "Remove", () => removeTasks(tasks), { disabled: none, className: "danger" }],
  ];
}

/** A pane's heading while tasks are being selected. On phones the actions
    take the place of the tabs. */
function selectionHead() {
  return [
    h("h2", {}, `${selectedTasks().length} selected`),
    h("span", { className: "space" }),
    ...(isPhone() ? [] : selectionActions().map(([picture, label, run, { className = "", ...props }]) =>
      h("button", { type: "button", title: label, ariaLabel: label, onclick: run, className: `quiet ${className}`, ...props },
        icon(picture), h("span", { className: "label" }, label)))),
    button("Cancel", stopSelecting),
  ];
}

const selectedTasks = () => shownTasks().filter((task) => view.selected?.has(task.id));

function stopSelecting() {
  view.selected = view.anchor = null;
  draw();
}

/** The phone view's tabs. */
function drawTabs() {
  if (!isPhone()) return $("tabs").replaceChildren();
  if (view.selected) {
    $("tabs").replaceChildren(...selectionActions().map(([picture, label, run, props]) =>
      h("button", { type: "button", onclick: run, ...props }, icon(picture), label)));
    return;
  }
  const tab = (picture, label, current, onclick, badge) =>
    h("button", { type: "button", onclick, "aria-current": String(current) },
      icon(picture), label, badge ? h("span", { className: "badge" }, String(badge)) : null);
  $("tabs").replaceChildren(
    tab("buckets", "Buckets", view.focus === "buckets", () => go("buckets")),
    tab("today", "Today", view.focus === "tasks" && view.today && !view.search, () => go("tasks", { today: true }), dueToday()),
    tab("list", "Tasks", view.focus === "tasks" && (!view.today || !!view.search), () => go("tasks", { today: false })),
    tab("done", "Done", view.focus === "done", () => go("done", { search: "" })));
}

$("add").addEventListener("click", () => addTask());

// --- Dialogs

/**
 * Opens a dialog and resolves to what `close` was called with, or undefined
 * if it was dismissed. `build(close)` returns its form's children. `submit`
 * runs on Enter or the main button; if it throws, the error is shown and the
 * dialog stays open. `leaving` can refuse to dismiss it.
 */
function dialog({ className = "", near, build, submit, leaving }) {
  return new Promise((resolve) => {
    const problem = h("p", { className: "error problem", role: "alert" });
    let result;
    const close = (value) => {
      result = value;
      element.close();
    };
    const dismiss = async () => {
      if (!leaving || await leaving()) close();
    };
    const form = h("form", {
      onsubmit: async (event) => {
        event.preventDefault();
        if (form.dataset.busy) return;
        form.dataset.busy = "yes";
        problem.textContent = "";
        try {
          close(await submit());
        } catch (err) {
          problem.textContent = err.message;
          problem.scrollIntoView({ block: "nearest" });
        }
        delete form.dataset.busy;
      },
    });
    const element = h("dialog", {
      className,
      oncancel: (event) => {
        event.preventDefault();
        dismiss();
      },
      onclose: () => {
        element.remove();
        resolve(result);
      },
      onclick: (event) => event.target === element && dismiss(),
      onkeydown: (event) => {
        if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) form.requestSubmit();
      },
    }, form);
    form.append(...build({ close, dismiss, problem }));
    document.body.append(element);
    element.showModal();
    if (near && !isPhone()) placeNear(element, near);
    element.querySelector("[autofocus]")?.focus();
  });
}

/** Where the button that was clicked last is, or null if a key came after. */
let clicked = null;
document.addEventListener("keydown", () => { clicked = null; }, true);
document.addEventListener("click", (event) => {
  clicked = event.target.closest("button")?.getBoundingClientRect() ?? null;
}, true);

/** Puts a menu below its button, or above if there's no room. */
function placeNear(element, near) {
  const { offsetWidth: width, offsetHeight: height } = element;
  const below = near.bottom + 4;
  const top = below + height < innerHeight - 8 ? below : Math.max(near.top - 4 - height, 8);
  element.classList.add("placed");
  element.style.left = `${Math.max(8, Math.min(near.left, innerWidth - width - 8))}px`;
  element.style.top = `${Math.min(top, Math.max(8, innerHeight - height - 8))}px`;
}

const dialogHead = (title, dismiss, ...buttons) => h("div", { className: "head" },
  h("h2", {}, title), ...buttons, iconButton("close", "Close", dismiss));

/** Asks for one line of text; `submit` gets it. */
function prompt(title, submit, { value = "", action = "Save", type = "text", hint, ...props } = {}) {
  const input = h("input", { type, value, ariaLabel: title, autocomplete: "off", required: true, autofocus: true, ...props });
  return dialog({
    build: ({ dismiss, problem }) => [
      dialogHead(title, dismiss, h("button", { className: "primary" }, action)),
      h("div", { className: "content" }, input, hint ? h("p", { className: "muted hint" }, hint) : null, problem),
    ],
    submit: () => submit(input.value),
  });
}

/** A yes/no question, answered by `y` and `n` too. Resolves to true or false. */
async function confirm(question, action, danger = true) {
  const answer = await dialog({
    className: "question",
    build: ({ close }) => [h("div", {
      className: "content",
      tabIndex: -1,
      autofocus: true,
      onkeydown: ({ key }) => {
        if (key === "y") close(true);
        if (key === "n") close(false);
      },
    },
    h("p", {}, question),
    h("div", { className: "buttons" },
      button("Cancel", () => close(false)),
      button(action, () => close(true), { className: danger ? "danger" : "primary" })))],
    submit: () => undefined,
  });
  return answer === true;
}

/** A menu; resolves to the picked option's value. */
function pick(title, options) {
  return dialog({
    className: "menu",
    near: clicked,
    build: ({ close, dismiss }) => [
      dialogHead(title, dismiss),
      h("div", { className: "content" },
        ...options.map(([label, value, className]) => button(label, () => close(value), { className }))),
    ],
    submit: () => undefined,
  });
}

// --- Buckets

const addBucket = () => prompt("New bucket", async (name) => {
  const known = new Set(data.buckets.map((bucket) => bucket.id));
  await act("do", { op: "add_bucket", name });
  const added = data.buckets.find((bucket) => !known.has(bucket.id));
  if (added) go("tasks", { today: false, bucket: added.id });
}, { action: "Add" });

const renameBucket = (bucket) => prompt("Rename bucket",
  (name) => act("do", { op: "rename_bucket", bucket: bucket.id, name }), { value: bucket.name });

const activateBucket = (bucket) => change({ op: "use_bucket", bucket: bucket.id });

async function removeBucket(bucket) {
  if (await confirm(`Remove bucket ${bucket.name} and its ${bucket.total} task(s)?`, "Remove")) {
    await change({ op: "remove_bucket", bucket: bucket.id });
  }
}

async function bucketMenu(bucket) {
  const run = await pick(bucket.name, [
    ...(bucket.active ? [] : [["Make active", activateBucket]]),
    ["Rename", renameBucket],
    ["Remove", removeBucket, "danger"],
  ]);
  run?.(bucket);
}

const unlock = () => prompt("Password for private buckets",
  (password) => act("unlock", { password }), { type: "password", action: "Unlock" });

const lock = () => quietly("lock");

// --- Tasks

/** Adds a task from a quick-add line to the bucket shown. */
async function createTask(description) {
  const known = new Set(ids(data.open));
  await act("do", { op: "add_task", bucket: view.bucket, description, edits: view.today ? { due: "today" } : {} });
  // It may have gone to another bucket.
  const added = data.open.find((task) => !known.has(task.id));
  if (view.search) go("tasks", { search: "" });
  view.focus = "tasks";
  if (tasksIn("tasks").includes(added)) view.cursor.tasks = added.id;
  draw();
}

const QUICK_ADD = "You can end with a date, priority, repeat or bucket: Pay rent fri high every month #home";

/** Asks for a new task: in the box above the list, or on phones in a dialog. */
function addTask() {
  const bucket = bucketById(view.bucket);
  if (!bucket) return addBucket();
  if (!isPhone()) {
    if (view.selected || view.search || view.focus !== "tasks") go("tasks", { search: "" });
    $("new-task").focus();
    return;
  }
  return prompt(`New task in ${bucket.name}${view.today ? ", due today" : ""}`, createTask, {
    action: "Add", autocapitalize: "sentences", enterKeyHint: "done", hint: QUICK_ADD,
  });
}

$("new-task").title = QUICK_ADD;
$("composer").addEventListener("submit", async (event) => {
  event.preventDefault();
  const input = $("new-task");
  const text = input.value;
  if (!text.trim() || $("composer").dataset.busy) return;
  $("composer").dataset.busy = "yes";
  try {
    await createTask(text);
    // Unless more was typed meanwhile.
    if (input.value === text) input.value = "";
  } catch (err) {
    sayError(err);
  }
  delete $("composer").dataset.busy;
});

/** Adds a subtask to the task, or another one next to a subtask. */
function addSubtask(task) {
  const parent = taskById(task.parent) ?? task;
  return prompt(`New subtask of #${parent.num}`, async (description) => {
    const known = new Set(ids(data.open));
    await act("do", newSubtask(parent, description));
    view.focus = "tasks";
    view.cursor.tasks = data.open.find((other) => !known.has(other.id))?.id ?? view.cursor.tasks;
    draw();
  }, { action: "Add", autocapitalize: "sentences", enterKeyHint: "done" });
}

const newSubtask = (parent, description) =>
  ({ op: "add_subtask", parent: parent.id, description, edits: view.today ? { due: "today" } : {} });

const ids = (tasks) => tasks.map((task) => task.id);

/** Marks tasks done, or reopens them if they all are. */
async function toggleDone(tasks) {
  const status = tasks.every((task) => task.done) ? "todo" : "done";
  if (await change({ op: "edit_tasks", ids: ids(tasks), edits: { status } })) stopSelecting();
}

/** Pushes tasks to tomorrow, or to next Monday. */
async function snoozeTasks(tasks, nextWeek = false) {
  if (await change({ op: "snooze_tasks", ids: ids(tasks), next_week: nextWeek })) stopSelecting();
}

async function pickSnooze(tasks) {
  const nextWeek = await pick(`Snooze ${describeTasks(tasks)} to`, [["Tomorrow", false], ["Next week", true]]);
  if (nextWeek !== undefined) await snoozeTasks(tasks, nextWeek);
}

/** Undoes the last change, wherever on this computer it was made. */
async function undoLast() {
  if (!data.undo) return say("Nothing to undo", { error: true });
  const { id, summary } = data.undo;
  if (await confirm(`Undo the last change: ${summary}?`, "Undo", false)) await change({ op: "undo", change: id });
}

/** Starts a search: in the sidebar's box, or on phones in a dialog. */
function searchTasks() {
  if (!isPhone()) return $("search").select();
  return prompt("Search all buckets", (words) => {
    go("tasks", { search: words.trim() });
    showFound();
  }, { value: view.search ?? "", action: "Search", type: "search", enterKeyHint: "search", autocapitalize: "off" });
}

/** Turns to the done tasks if a search found nothing else. */
function showFound() {
  if (view.search && !tasksIn("tasks").length && tasksIn("done").length) go("done");
}

$("search").addEventListener("input", () => go("tasks", { search: $("search").value.trim() }));

/** Leaves the search and new-task boxes with Escape, and the search with Enter. */
document.addEventListener("keydown", (event) => {
  const input = event.target;
  if (input !== $("search") && input !== $("new-task")) return;
  if (event.isComposing) return;
  if (event.key === "Escape") {
    event.preventDefault();
    input.value = "";
    input.blur();
    if (input === $("search") && view.search) endSearch();
  } else if (event.key === "Enter" && input === $("search")) {
    input.blur();
    showFound();
  }
});

const endSearch = () => go("tasks", { search: "" });

async function cyclePriority(tasks) {
  const { options, short } = field(tasks[0], "priority");
  const priority = options[(options.indexOf(short) + 1) % options.length];
  await change({ op: "edit_tasks", ids: ids(tasks), edits: { priority } });
}

const describeTasks = (tasks) => (tasks.length === 1 ? `#${tasks[0].num} "${tasks[0].description}"` : `${tasks.length} tasks`);

/** How many subtasks go along with `tasks`, besides those among them. */
function andSubtasks(tasks) {
  const others = tasks.flatMap(subtasksOf).filter((task) => !tasks.includes(task)).length;
  return others ? ` and ${others} subtask${others === 1 ? "" : "s"}` : "";
}

async function moveTasks(tasks) {
  const others = data.buckets.filter((bucket) => tasks.some((task) => task.bucket !== bucket.id));
  if (!others.length) return say("There is no other bucket to move to", { error: true });
  const to = await pick(`Move ${describeTasks(tasks)} to`, others.map((bucket) => [bucket.name, bucket.id]));
  if (!to || !await change({ op: "move_tasks", ids: ids(tasks), bucket: to })) return false;
  stopSelecting();
  return true;
}

async function removeTasks(tasks) {
  if (!await confirm(`Remove ${describeTasks(tasks)}${andSubtasks(tasks)}?`, "Remove")) return false;
  if (!await change({ op: "remove_tasks", ids: ids(tasks) })) return false;
  stopSelecting();
  return true;
}

/** The expanded view: every field, the editable ones as inputs. */
async function openTask(task, focus) {
  const inputs = new Map();
  const editors = task.fields.filter((f) => f.editable).map((f) => fieldEditor(f, inputs, f.key === focus));
  const facts = task.fields.filter((f) => !f.editable && f.detailed)
    .flatMap((f) => [h("dt", {}, f.label), h("dd", {}, f.long)]);
  // Only what was changed here is sent, so other devices' edits stay.
  const edits = () => Object.fromEntries([...inputs]
    .filter(([key, read]) => read() !== field(task, key).short).map(([key, read]) => [key, read()]));
  const parent = taskById(task.parent);
  const subtasks = parent ? null : subtaskEditor(task);
  const changed = () => Object.keys(edits()).length > 0 || subtasks?.typed();
  const save = async () => {
    // First what was typed as a new subtask, which would reopen a done task.
    await subtasks?.add();
    if (Object.keys(edits()).length) await act("do", { op: "edit_tasks", ids: [task.id], edits: edits() });
  };

  const action = (picture, label, onclick, props) => h("button", { type: "button", onclick, ...props }, icon(picture), label);
  const next = await dialog({
    className: "large panel",
    build: ({ close, dismiss, problem }) => {
      // Moving on to something else saves what was typed first.
      const then = (value) => async () => {
        try {
          await save();
          close(value);
        } catch (err) {
          problem.textContent = err.message;
        }
      };
      return [
        dialogHead(`#${task.num} in ${bucketById(task.bucket)?.name ?? ""}`, dismiss,
          h("button", { className: "primary" }, "Save")),
        h("div", { className: "content" },
          problem,
          parent ? h("div", { className: "field" }, h("span", { className: "label" }, "Subtask of"),
            button(parent.description, then(() => openTask(taskById(parent.id))), { className: "link" })) : null,
          ...editors,
          subtasks?.draw(then, problem),
          h("div", { className: "buttons" },
            action("notes", task.notes ? "Notes" : "Add notes", then(openNotes)),
            ...(task.done ? [] : [
              action("snooze", "Tomorrow", then((task) => snoozeTasks([task])), { title: "Snooze to tomorrow" }),
              action("snooze", "Next week", then((task) => snoozeTasks([task], true)), { title: "Snooze to next week" }),
            ]),
            action("move", "Move", then((task) => moveTasks([task]))),
            action("trash", "Remove", async () => await removeTasks([task]) && close(), { className: "danger" })),
          h("dl", { className: "facts" }, ...facts)),
      ];
    },
    submit: save,
    leaving: () => !changed() || confirm("Discard your changes?", "Discard"),
  });
  redrawDialog = null;
  const latest = data && taskById(task.id);
  if (latest) next?.(latest);
}

/** Redraws the parts of the open dialog that show other tasks. */
let redrawDialog = null;

/** A task's subtasks, which are ticked off and added at once. */
function subtaskEditor(task) {
  const input = h("input", {
    ariaLabel: "New subtask", placeholder: "New subtask", autocomplete: "off",
    autocapitalize: "sentences", enterKeyHint: "done",
  });
  const typed = () => input.value.trim() !== "";
  const add = async () => {
    if (!typed()) return;
    await act("do", newSubtask(task, input.value));
    input.value = "";
  };
  const draw = (then, problem) => {
    const tryTo = (run) => async () => {
      problem.textContent = "";
      await run().catch((err) => { problem.textContent = err.message; });
    };
    input.addEventListener("keydown", (event) => {
      if (event.key !== "Enter" || event.isComposing || event.metaKey || event.ctrlKey) return;
      event.preventDefault();
      tryTo(add)();
    });
    const label = h("span", { className: "label" });
    const list = h("div", {});
    redrawDialog = () => {
      const subtasks = subtasksOf(task);
      label.textContent = subtasks.length ? `Subtasks (${progress(subtasks)})` : "Subtasks";
      list.replaceChildren(...subtasks.map((subtask) => h("div", { className: `row${subtask.done ? " is-done" : ""}` },
        button(tick(subtask.done), tryTo(() => act("do", {
          op: "edit_tasks", ids: [subtask.id], edits: { status: subtask.done ? "todo" : "done" },
        })), { className: "check", ariaLabel: `${subtask.done ? "Reopen" : "Finish"} ${subtask.description}` }),
        h("button", { type: "button", className: "open", onclick: then(() => openTask(taskById(subtask.id))) },
          h("span", { className: "description" }, h("span", { className: "text" }, subtask.description))))));
    };
    redrawDialog();
    return h("div", { className: "field" }, label, list,
      h("div", { className: "adder" }, input, button("Add", tryTo(add))));
  };
  return { typed, add, draw };
}

/** One editable field; `inputs` gets a function reading its value. */
function fieldEditor(f, inputs, focused) {
  const id = `field-${f.key}`;
  if (f.kind === "choice") {
    const radios = f.options.map((option) => h("input", {
      type: "radio", name: id, value: option, defaultChecked: option === f.short,
      autofocus: focused && option === f.short,
    }));
    inputs.set(f.key, () => radios.find((radio) => radio.checked).value);
    return h("div", { className: "field", role: "radiogroup", ariaLabel: f.label },
      h("span", { className: "label" }, f.label),
      h("div", { className: "choices" }, ...radios.map((radio) => h("label", {}, radio, h("span", {}, radio.value)))));
  }
  const label = h("label", { htmlFor: id }, f.label);
  if (f.kind === "time") {
    const input = h("input", {
      id, value: f.short, autofocus: focused, autocomplete: "off", autocapitalize: "off", spellcheck: false,
      placeholder: "fri, 3d, 2026-10-12 17:00",
    });
    const calendar = h("input", { type: "date", ariaLabel: `${f.label}: pick a date`, onchange: () => { input.value = calendar.value; } });
    inputs.set(f.key, () => input.value.trim());
    return h("div", { className: "field" }, label, input,
      h("div", { className: "quick" },
        ...["today", "tomorrow", "mon", "1w"].map((when) => button(when, () => { input.value = when; })),
        button("none", () => { input.value = ""; }), calendar));
  }
  if (f.key === "repeat") {
    const input = h("input", {
      id, value: f.short, autofocus: focused, autocomplete: "off", autocapitalize: "off", spellcheck: false,
      placeholder: "every mon, thu · every 2 weeks",
    });
    inputs.set(f.key, () => input.value.trim());
    return h("div", { className: "field" }, label, input,
      h("div", { className: "quick" },
        ...["daily", "weekdays", "weekly", "monthly"].map((often) => button(often, () => { input.value = often; })),
        button("none", () => { input.value = ""; })));
  }
  const input = h("textarea", { id, value: f.short, rows: f.short.split("\n").length, autofocus: focused });
  // The description is one line: Enter saves.
  if (f.key === "description") {
    input.addEventListener("keydown", (event) => {
      if (event.key === "Enter" && !event.isComposing) {
        event.preventDefault();
        input.form.requestSubmit();
      }
    });
  }
  inputs.set(f.key, () => input.value);
  return h("div", { className: "field" }, label, input);
}

/** A task's markdown notes, as text. */
async function openNotes(task) {
  let was;
  try {
    was = (await request(`/api/notes/${task.id}`)).text;
  } catch (err) {
    return sayError(err);
  }
  const initial = was ?? `# ${task.description}\n\n`;
  const text = h("textarea", { className: "notes", value: initial, ariaLabel: "Notes", autofocus: true });
  // The browser may have changed line endings, so compare what it holds.
  const shown = text.value;
  await dialog({
    className: "large page",
    build: ({ dismiss, problem }) => [
      dialogHead(`Notes · #${task.num}`, dismiss, h("button", { className: "primary" }, "Save")),
      problem, text,
    ],
    submit: () => act("do", { op: "write_notes", id: task.id, text: text.value, was }),
    leaving: () => text.value === shown || confirm("Discard your changes?", "Discard"),
  });
}

// --- Keys, as in the TUI

const KEYS = [
  ["Move up and down", "j", "k"], ["Select several", "J", "K"], ["Buckets or tasks", "h", "l"], ["Next pane", "Tab"],
  ["Add a task or bucket", "a"], ["Add a subtask", "A"], ["Edit a task or bucket", "e"], ["Notes", "o"],
  ["Done or reopen", "Space"], ["Status", "s"], ["Priority", "p"], ["Due date", "d"],
  ["Snooze to tomorrow", "z"], ["Snooze to next week", "Z"], ["Move to a bucket", "m"], ["Remove", "r"],
  ["Make a bucket active", "u"], ["Today", "t"], ["Search", "/"], ["Undo", "U"], ["Sync", "S"],
  ["Unlock or lock private", "P", "L"], ["Cancel", "Esc"], ["These shortcuts", "?"],
];

const showKeys = () => dialog({
  className: "shortcuts",
  build: ({ dismiss }) => [
    dialogHead("Keyboard shortcuts", dismiss),
    h("div", { className: "content" }, ...KEYS.map(([label, ...keys]) =>
      h("div", {}, h("span", {}, label), h("span", {}, ...keys.map((key) => h("kbd", {}, key)))))),
  ],
  submit: () => undefined,
});

function step(by, extend) {
  if (view.focus === "buckets") {
    const at = data.buckets.findIndex((bucket) => bucket.id === view.bucket);
    const to = data.buckets[Math.min(Math.max(at + by, 0), data.buckets.length - 1)];
    if (to) go("buckets", { today: false, bucket: to.id });
  } else {
    const list = ids(shownTasks());
    const at = list.indexOf(view.cursor[view.focus]);
    const to = Math.min(Math.max(at + by, 0), list.length - 1);
    if (to < 0) return;
    if (extend) {
      view.anchor ??= list[Math.max(at, 0)];
      const from = Math.max(list.indexOf(view.anchor), 0);
      view.selected = new Set(list.slice(Math.min(from, to), Math.max(from, to) + 1));
    } else {
      view.selected = view.anchor = null;
    }
    view.cursor[view.focus] = list[to];
    draw();
  }
  document.querySelector(".focused .cursor")?.scrollIntoView({ block: "nearest" });
}

function nextPane(by) {
  const panes = ["buckets", "tasks", "done"];
  go(panes[(panes.indexOf(view.focus) + by + panes.length) % panes.length]);
}

const everywhereKeys = {
  j: () => step(1), ArrowDown: () => step(1),
  k: () => step(-1), ArrowUp: () => step(-1),
  J: () => step(1, true), K: () => step(-1, true),
  h: () => go("buckets"), ArrowLeft: () => go("buckets"),
  l: () => go("tasks"), ArrowRight: () => go("tasks"),
  t: () => go("tasks", { today: view.focus === "done" || !view.today }),
  "/": searchTasks,
  "?": showKeys,
  U: undoLast,
  S: () => quietly("sync"),
  P: () => (data.locked ? unlock() : say("No locked private buckets", { error: true })),
  L: lock,
  Escape: () => {
    if (view.selected) stopSelecting();
    else if (view.search) endSearch();
    else say("");
  },
};

const bucketKeys = { e: renameBucket, r: removeBucket, Delete: removeBucket, u: activateBucket };

const oneTaskKeys = {
  A: addSubtask,
  e: openTask, x: openTask, Enter: openTask, o: openNotes,
  s: (task) => openTask(task, "status"),
  d: (task) => openTask(task, "due"),
};

const taskKeys = {
  z: (tasks) => snoozeTasks(tasks), Z: (tasks) => snoozeTasks(tasks, true),
  " ": toggleDone, p: cyclePriority, m: moveTasks, r: removeTasks, Delete: removeTasks,
};

document.addEventListener("keydown", (event) => {
  if (!data || document.querySelector("dialog") || event.target instanceof HTMLInputElement) return;
  if ((event.metaKey || event.ctrlKey) && !event.shiftKey && !event.altKey && event.key === "z") {
    event.preventDefault();
    undoLast();
    return;
  }
  if (event.metaKey || event.ctrlKey || event.altKey) return;
  const onButton = event.target instanceof HTMLButtonElement;
  if (onButton && ["Enter", " ", "Tab"].includes(event.key)) return;
  let { key } = event;
  if (event.shiftKey && key === "ArrowDown") key = "J";
  if (event.shiftKey && key === "ArrowUp") key = "K";

  let run = everywhereKeys[key];
  if (key === "Tab") run = () => nextPane(event.shiftKey ? -1 : 1);
  if (key === "a") run = view.focus === "buckets" ? addBucket : addTask;
  if (!run && view.focus === "buckets") {
    const bucket = bucketById(view.bucket);
    if (bucket && bucketKeys[key]) run = () => bucketKeys[key](bucket);
  } else if (!run) {
    const selected = view.selected?.size ? selectedTasks() : null;
    const task = currentTask();
    if (taskKeys[key] && (selected || task)) run = () => taskKeys[key](selected ?? [task]);
    else if (oneTaskKeys[key] && task && !selected) run = () => oneTaskKeys[key](task);
  }
  if (!run) return;
  event.preventDefault();
  // Shows the highlighted task until the mouse or a finger takes over.
  document.documentElement.classList.add("keyboard");
  run();
});

document.addEventListener("pointerdown", () => document.documentElement.classList.remove("keyboard"));

// --- Starting

async function start() {
  const answer = await request("/api/state");
  $("sign-in").hidden = true;
  $("app").hidden = false;
  show(answer);
  draw();
  poll();
}

chooseView();
start().catch((err) => {
  if (err instanceof SignedOut) return;
  showSignIn();
  $("sign-in-error").textContent = err.message;
});
