// kru in the browser: the TUI's panes and keys, made for touch as well.
//
// The page holds only view state (what is focused, selected or open). It
// draws `data`, the server's description of the store, and sends changes to
// the server, which answers with the new `data`.

const $ = (id) => document.getElementById(id);

/** What the server last sent; see `state` in web/api.rs. */
let data = null;

const view = {
  /** "buckets", "tasks" or "done". Phones show only this pane. */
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
  for (const id of ["buckets", "tasks", "done"]) $(id).replaceChildren();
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

// --- The footer message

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
  drawBuckets();
  drawTasks();
  drawDone();
  drawTabs();
  $("keys").textContent = keyHints();
  for (const pane of document.querySelectorAll(".pane")) {
    pane.classList.toggle("focused", pane.id === view.focus);
  }
}

/** Replaces a pane's contents, keeping its scroll position. */
function fill(pane, ...children) {
  const top = pane.querySelector(".scroll")?.scrollTop ?? 0;
  const shown = pane.dataset.shown;
  pane.dataset.shown = pane.id === "tasks" ? (view.search ?? (view.today ? "today" : view.bucket)) : pane.id;
  pane.replaceChildren(...children.filter(Boolean));
  if (shown === pane.dataset.shown) pane.querySelector(".scroll").scrollTop = top;
}

function drawBuckets() {
  const due = data.open.filter((task) => task.today).length;
  const rows = [
    h("div", { className: `row bucket${view.today ? " current" : ""}` },
      h("button", { type: "button", className: "open", onclick: () => go("tasks", { today: true }) },
        h("span", { className: "marker" }, ""),
        h("span", { className: "name" }, "Due today"),
        h("span", { className: "muted" }, `(${due})`))),
    ...data.buckets.map((bucket) => {
      const current = !view.today && bucket.id === view.bucket;
      return h("div", { className: `row bucket${current ? " current cursor" : ""}` },
        h("button", { type: "button", className: "open", onclick: () => go("tasks", { today: false, bucket: bucket.id }) },
          h("span", { className: "marker", title: bucket.active ? "Active bucket" : "" }, bucket.active ? "*" : ""),
          h("span", { className: "name" }, bucket.name),
          bucket.private ? h("span", { title: "Private" }, "🔒") : null,
          h("span", { className: "muted" }, `(${bucket.open})`)),
        button("⋯", () => bucketMenu(bucket), { className: "more", ariaLabel: `Actions for ${bucket.name}` }));
    }),
  ];
  const unlocked = data.buckets.some((bucket) => bucket.private);
  const { sync } = data;
  fill($("buckets"),
    h("div", { className: "head" }, h("h2", {}, "Buckets"), button("+ add", addBucket)),
    h("div", { className: "scroll" },
      ...rows,
      data.buckets.length ? null : h("p", { className: "empty" }, "No buckets yet. Add one to start."),
      h("div", { className: "account" },
        data.locked ? h("p", { className: "muted" }, `🔒 ${data.locked} private bucket(s) locked`) : null,
        h("p", { className: sync.failed ? "error" : "muted" },
          !sync.set_up ? "Sync isn't set up on the computer (kru sync init)"
            : sync.running ? "Syncing…" : sync.message ?? "Sync is on"),
        h("div", { className: "buttons" },
          button("Search", searchTasks),
          data.undo ? button("Undo", undoLast) : null,
          sync.set_up ? button("Sync", () => quietly("sync"), { disabled: sync.running }) : null,
          data.locked ? button("Unlock", unlock) : null,
          unlocked ? button("Lock", lock) : null,
          button("Sign out", signOut, { className: "quiet" })))));
}

function drawTasks() {
  const bucket = bucketById(view.bucket);
  const tasks = tasksIn("tasks");
  if (view.search) {
    drawPane("tasks", `Found “${view.search}” (${tasks.length})`, tasks, true,
      `No open task matches “${view.search}”.`, button("clear", endSearch, { className: "quiet" }));
    return;
  }
  const title = view.today ? `Today (${tasks.length})` : bucket ? `Tasks in ${bucket.name}` : "Tasks";
  const empty = view.today ? "Nothing due today or overdue."
    : bucket ? "No open tasks. Add one to start." : "Add a bucket first, in Buckets.";
  drawPane("tasks", title, tasks, view.today, empty,
    button("search", searchTasks, { className: "quiet" }), bucket ? button("+ add", addTask) : null);
}

function drawDone() {
  if (view.search) {
    const found = tasksIn("done");
    drawPane("done", `Found in done (${found.length})`, found, true, "No done task matches.",
      button("clear", endSearch, { className: "quiet" }));
    return;
  }
  drawPane("done", `Done · all buckets (${data.done.length})`, tasksIn("done"), true, "Nothing done yet.");
}

function drawPane(name, title, tasks, withBucket, empty, ...extra) {
  const selecting = view.selected && view.focus === name;
  const head = selecting ? selectionBar() : h("div", { className: "head" },
    h("h2", {}, title),
    tasks.length ? button("select", () => {
      Object.assign(view, { focus: name, selected: new Set(), anchor: null });
      draw();
    }, { className: "quiet" }) : null,
    ...extra);
  if (!tasks.length) {
    fill($(name), head, h("div", { className: "scroll" }, h("p", { className: "empty" }, empty)));
    return;
  }

  const listed = new Set(ids(tasks));
  const columns = tasks[0].fields.filter((f) => f.listed).map((f) => f.key);
  const cells = (task) => [
    [String(task.num), "tone-info"],
    ...(withBucket ? [[bucketById(task.bucket)?.name ?? "", ""]] : []),
    ...columns.map((key) => [field(task, key).short, `tone-${field(task, key).tone}`]),
  ];
  const labels = ["#", ...(withBucket ? ["Bucket"] : []), ...columns.map((key) => field(tasks[0], key).label)];
  const rows = tasks.map((task) => [task, cells(task)]);
  // On wide screens the cells are columns, each as wide as its longest text.
  const widths = labels.map((label, i) =>
    Math.min(20, Math.max(label.length, ...rows.map(([, texts]) => texts[i][0].length))));

  const list = h("div", { className: "scroll" },
    h("div", { className: "columns" }, ...labels.map((label) => h("span", {}, label)), h("span", {}, "Description")),
    ...rows.map(([task, texts]) => taskRow(name, task, texts, selecting, listed.has(task.parent))));
  list.style.setProperty("--columns", widths.map((width) => `${width}ch`).join(" "));
  fill($(name), head, list);
}

function taskRow(pane, task, cells, selecting, nested) {
  const selected = selecting && view.selected.has(task.id);
  const pick = () => {
    view.selected.has(task.id) ? view.selected.delete(task.id) : view.selected.add(task.id);
    draw();
  };
  const parent = taskById(task.parent);
  const subtasks = subtasksOf(task);
  const classes = ["row", nested && "nested", task.done && "is-done", selected && "selected", view.cursor[pane] === task.id && "cursor"];
  return h("div", { className: classes.filter(Boolean).join(" ") },
    h("button", {
      type: "button",
      className: "check",
      ariaLabel: selecting ? `Select ${task.description}` : task.done ? `Reopen ${task.description}` : `Mark ${task.description} done`,
      ariaPressed: selecting ? String(selected) : undefined,
      onclick: selecting ? pick : () => toggleDone([task]),
    }, selecting ? (selected ? "(•)" : "( )") : task.done ? "[x]" : "[ ]"),
    h("button", {
      type: "button",
      className: "open",
      onclick: selecting ? pick : () => {
        view.focus = pane;
        view.cursor[pane] = task.id;
        draw();
        openTask(task);
      },
    }, h("div", { className: "body" },
      h("div", { className: "meta" }, ...cells.map(([text, tone]) => h("span", { className: tone }, text))),
      h("div", { className: "description" }, h("span", { className: "text" }, task.description),
        subtasks.length ? h("span", { className: "muted" }, ` (${progress(subtasks)})`) : null,
        parent && !nested ? h("span", { className: "muted" }, ` ‹ ${parent.description}`) : null,
        task.notes ? h("span", { className: "muted" }, " ≡") : null))),
    // In the today view, one tap puts a task off.
    pane === "tasks" && view.today && !selecting && !view.search
      ? button("→", () => snoozeTasks([task]), { className: "more", title: "Snooze to tomorrow", ariaLabel: `Snooze ${task.description} to tomorrow` })
      : null);
}

const progress = (subtasks) => `${subtasks.filter((task) => task.done).length}/${subtasks.length}`;

/** Replaces a pane's title while several tasks are being selected. */
function selectionBar() {
  const tasks = selectedTasks();
  const none = !tasks.length;
  const reopen = !none && tasks.every((task) => task.done);
  return h("div", { className: "head selection" },
    h("h2", {}, `${tasks.length} selected`),
    button("cancel", stopSelecting, { className: "quiet" }),
    button(reopen ? "reopen" : "done", () => toggleDone(tasks), { disabled: none }),
    button("priority", () => cyclePriority(tasks), { disabled: none }),
    button("snooze", () => pickSnooze(tasks), { disabled: none || tasks.some((task) => task.done) }),
    button("move", () => moveTasks(tasks), { disabled: none }),
    button("remove", () => removeTasks(tasks), { disabled: none, className: "danger" }));
}

const selectedTasks = () => shownTasks().filter((task) => view.selected?.has(task.id));

function stopSelecting() {
  view.selected = view.anchor = null;
  draw();
}

function drawTabs() {
  const due = data.open.filter((task) => task.today).length;
  const tab = (label, current, onclick) => button(label, onclick, { "aria-current": String(current) });
  $("tabs").replaceChildren(
    tab("Buckets", view.focus === "buckets", () => go("buckets")),
    tab(due ? `Today ${due}` : "Today", view.focus === "tasks" && view.today, () => go("tasks", { today: true })),
    tab("Tasks", view.focus === "tasks" && !view.today, () => go("tasks", { today: false })),
    tab("Done", view.focus === "done", () => go("done")));
}

// --- Dialogs

/**
 * Opens a dialog and resolves to what `close` was called with, or undefined
 * if it was dismissed. `build(close)` returns its form's children. `submit`
 * runs on Enter or the main button; if it throws, the error is shown and the
 * dialog stays open. `leaving` can refuse to dismiss it.
 */
function dialog({ large, build, submit, leaving }) {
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
      className: large ? "large" : "",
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
    element.querySelector("[autofocus]")?.focus();
  });
}

const dialogHead = (title, dismiss, ...buttons) => h("div", { className: "head" },
  button("✕", dismiss, { className: "quiet", ariaLabel: "Close" }), h("h2", {}, title), ...buttons);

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
      button(action, () => close(true), { className: danger ? "danger" : "primary" }),
      button("Cancel", () => close(false))))],
    submit: () => undefined,
  });
  return answer === true;
}

/** A list of buttons; resolves to the picked option's value. */
function pick(title, options) {
  return dialog({
    build: ({ close, dismiss }) => [
      dialogHead(title, dismiss),
      h("div", { className: "content stack" },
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

function addTask() {
  const bucket = bucketById(view.bucket);
  if (!bucket) return addBucket();
  const { today } = view;
  const title = `New task in ${bucket.name}${today ? ", due today" : ""}`;
  return prompt(title, async (description) => {
    const known = new Set(data.open.map((task) => task.id));
    await act("do", { op: "add_task", bucket: bucket.id, description, edits: today ? { due: "today" } : {} });
    // It may have gone to another bucket.
    const added = data.open.find((task) => !known.has(task.id));
    if (view.search) go("tasks", { search: "" });
    view.focus = "tasks";
    if (tasksIn("tasks").includes(added)) view.cursor.tasks = added.id;
    draw();
  }, {
    action: "Add", autocapitalize: "sentences", enterKeyHint: "done",
    hint: "End with what you like of: fri, tomorrow 5pm, high, every mon, #bucket",
  });
}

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

const searchTasks = () => prompt("Search all buckets", (words) => {
  go("tasks", { search: words.trim() });
  if (view.search && !tasksIn("tasks").length && tasksIn("done").length) go("done");
}, { value: view.search ?? "", action: "Search", type: "search", enterKeyHint: "search", autocapitalize: "off" });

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

  const next = await dialog({
    large: true,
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
        dialogHead(`Task #${task.num} · ${bucketById(task.bucket)?.name ?? ""}`, dismiss,
          h("button", { className: "primary" }, "Save")),
        h("div", { className: "content" },
          problem,
          parent ? h("div", { className: "field" }, h("span", { className: "label" }, "Subtask of"),
            button(parent.description, then(() => openTask(taskById(parent.id))), { className: "link" })) : null,
          ...editors,
          subtasks?.draw(then, problem),
          h("div", { className: "buttons" },
            button(task.notes ? "Notes" : "Add notes", then(openNotes)),
            ...(task.done ? [] : [
              button("→ tomorrow", then((task) => snoozeTasks([task]))),
              button("→ next week", then((task) => snoozeTasks([task], true))),
            ]),
            button("Move", then((task) => moveTasks([task]))),
            button("Remove", async () => await removeTasks([task]) && close(), { className: "danger" })),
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
        button(subtask.done ? "[x]" : "[ ]", tryTo(() => act("do", {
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
    large: true,
    build: ({ dismiss, problem }) => [
      dialogHead(`Notes · #${task.num}`, dismiss, h("button", { className: "primary" }, "Save")),
      problem, text,
    ],
    submit: () => act("do", { op: "write_notes", id: task.id, text: text.value, was }),
    leaving: () => text.value === shown || confirm("Discard your changes?", "Discard"),
  });
}

// --- Keys, as in the TUI

function keyHints() {
  if (view.selected) return "j/k move · J/K extend · space done/reopen · p priority · z/Z snooze · m move · r remove · esc clear";
  const everywhere = "t today · / search · U undo · P/L unlock/lock · S sync · tab next pane";
  if (view.focus === "buckets") return `j/k move · a add · e rename · r remove · u use · ${everywhere}`;
  const task = "A add subtask · e edit · o notes · s status · p priority · d due · z/Z snooze · m move · r remove";
  return `j/k move · J/K select · ${view.focus === "tasks" ? "a add · " : ""}space ${view.focus === "tasks" ? "done" : "reopen"} · ${task} · ${everywhere}`;
}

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
  t: () => go("tasks", { today: !view.today }),
  "/": searchTasks,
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
  if (!data || document.querySelector("dialog")) return;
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
  document.body.classList.add("keyboard");
  run();
});

// --- Starting

async function start() {
  const answer = await request("/api/state");
  $("sign-in").hidden = true;
  $("app").hidden = false;
  show(answer);
  draw();
  poll();
}

start().catch((err) => {
  if (err instanceof SignedOut) return;
  showSignIn();
  $("sign-in-error").textContent = err.message;
});
