"use strict";

const element = (id) => document.getElementById(id);
const formatTime = (value) => value ? new Date(value).toLocaleString("zh-CN") : "—";
const phases = { scheduled: "未开始", running: "进行中", ended: "已结束" };
const stages = { ready: "就绪", recording: "录像中", finalizing: "收尾中", finished: "已结束" };
const errorMessages = {
  ADMIN_AUTH_REQUIRED: "管理员令牌无效或已轮换，请重新登录。",
  INVALID_INPUT: "输入无效，请检查考试时间、录像参数或学号。",
  NOT_FOUND: "未找到对应记录。",
  CONFLICT: "考试状态已变化，当前操作无法执行。",
  STORAGE_BUSY: "服务端正在处理其他写入，请稍后重试。",
  BODY_TOO_LARGE: "导入内容过大，请分批操作。",
  ROSTER_FILE_UNREADABLE: "无法读取名单，请检查 Excel 文件或 CSV 编码和格式。",
  ROSTER_FILE_HEADER: "首行须包含一个「学号」列。",
  ROSTER_FILE_NUMBER: "学号须为 1–20 位数字。Excel 中超过 15 位或带前导零的学号请存为文本。",
  ROSTER_FILE_EMPTY: "文件中没有可导入的学号。",
  ROSTER_FILE_TOO_MANY: "名单超过 10,000 条，请拆分后导入。",
  ROSTER_FILE_FORMAT: "请选择 .xlsx 或 .csv 文件。",
};
const rosterForms = ["import-form", "roster-file-form"];
let session = null;
let selection = null;
let evidenceRequest = null;
let eventState = null;
let incidentState = null;
let view = "exams";

function node(tag, text) {
  const result = document.createElement(tag);
  if (text !== undefined) result.textContent = text;
  return result;
}

function notice(text = "", failed = false) {
  const target = element("notice");
  target.textContent = text;
  target.hidden = !text;
  target.classList.toggle("error", failed);
}

function report(error) {
  if (error.name !== "AbortError") notice(error.message, true);
}

function resetSession() {
  session?.controller.abort();
  session = null;
  selection = null;
  evidenceRequest = null;
  element("login-form").reset();
  element("create-form").reset();
  for (const id of rosterForms) element(id).reset();
  element("exam-select").replaceChildren();
  element("exam-summary").textContent = "请选择一场考试";
  element("refresh-dashboard").disabled = false;
  element("refresh-dashboard").textContent = "刷新";
  renderRoster([], null);
  clearEvidence("请选择考试");
  element("dashboard").hidden = true;
  element("logout").hidden = true;
  element("login").hidden = false;
  element("token").focus();
  notice();
}

async function request(path, { method = "GET", data, file, allowMissing = false } = {}) {
  const active = session;
  if (!active) throw new DOMException("Session ended", "AbortError");
  const headers = { Authorization: `Bearer ${active.token}` };
  if (data !== undefined) headers["Content-Type"] = "application/json";
  const response = await fetch(`/api/admin${path}`, {
    method, headers, body: data === undefined ? file : JSON.stringify(data),
    cache: "no-store", credentials: "omit", redirect: "error", signal: active.controller.signal,
  });
  active.controller.signal.throwIfAborted();
  if (response.status === 401) {
    resetSession();
    notice(errorMessages.ADMIN_AUTH_REQUIRED, true);
    throw new Error(errorMessages.ADMIN_AUTH_REQUIRED);
  }
  if (response.status === 404 && allowMissing) return null;
  if (response.status === 204) return null;
  const result = await response.json().catch(() => null);
  active.controller.signal.throwIfAborted();
  if (!response.ok) {
    const message = errorMessages[result?.code] ?? `请求失败（HTTP ${response.status}）。`;
    const location = result?.sheet
      ? `工作表「${result.sheet}」第 ${result.row} 行`
      : `CSV 第 ${result?.row} 条记录（含表头）`;
    const error = new Error(result?.row ? `${location}。 ${message}` : message);
    error.code = result?.code;
    throw error;
  }
  if (result === null) throw new Error("服务端返回了无效的响应。");
  return result;
}

function option(value, label) {
  const item = node("option", label);
  item.value = value;
  return item;
}

function showExams(exams, preferred) {
  const picker = element("exam-select");
  const retained = preferred ?? picker.value;
  picker.replaceChildren(...exams.map((exam) => option(exam.id, `${exam.title} · ${phases[exam.phase] ?? exam.phase}`)));
  if (exams.some((exam) => exam.id === retained)) picker.value = retained;
  if (!exams.length) picker.append(option("", "暂无考试"));
  if (picker.value !== selection?.id) chooseExam();
}

function chooseExam() {
  const id = element("exam-select").value;
  selection = id ? { id, pending: false, rendered: "" } : null;
  element("roster-file-form").reset();
  element("exam-summary").textContent = id ? "正在加载考试…" : "暂无考试，可在下方创建";
  element("poll-status").textContent = "每 5 秒刷新";
  element("student-select").value = "";
  renderRoster([], null);
  clearEvidence(id ? "正在加载…" : "请选择考试");
  if (id) {
    refreshRoster().catch(report);
    if (view === "evidence") loadEvidence();
  }
}

function selectView(name) {
  view = name;
  for (const button of document.querySelectorAll("[data-view]")) {
    const active = button.dataset.view === name;
    button.setAttribute("aria-pressed", active);
    element(button.dataset.view).hidden = !active;
  }
}

async function refreshDashboard() {
  const active = session;
  const button = element("refresh-dashboard");
  if (!active || button.disabled) return;
  button.disabled = true;
  button.textContent = "刷新中…";
  try {
    const exams = await request("/exams");
    if (active !== session) return;
    const current = selection;
    showExams(exams);
    if (current && selection === current) {
      await Promise.all([
        refreshRoster(true),
        view === "evidence" ? loadEvidence({ keepPage: true }) : null,
      ]);
    }
  } catch (error) {
    if (active === session) report(error);
  } finally {
    if (active === session) {
      button.disabled = false;
      button.textContent = "刷新";
    }
  }
}

function renderRoster(rows, exam, studentEnrollments = []) {
  const enrollments = [];
  const tableRows = [];
  const picker = element("student-select");
  const previousStudent = picker.value;
  const options = [option("", "全部考生（仅异常）")];
  const numbersByUser = new Map();
  const pending = [];
  for (const entry of studentEnrollments) {
    if (entry.oj_user_id !== null) {
      numbersByUser.set(entry.oj_user_id, entry.student_number);
    } else if (entry.enrolled) {
      pending.push({ ...entry, runtime: null });
    }
  }
  for (const row of [...pending, ...rows]) {
    const id = row.oj_user_id;
    const number = row.student_number ?? numbersByUser.get(id);
    const label = number ?? id;
    if (row.enrolled) {
      const item = node("li", id === null ? label + "（待绑定）" : label);
      const remove = node("button", "撤销报名");
      remove.disabled = exam?.phase !== "scheduled";
      remove.addEventListener("click", async () => {
        if (!window.confirm(`撤销 ${label} 的报名？`)) return;
        const current = selection;
        remove.disabled = true;
        try {
          const entry = id === null ? `student-enrollments/${encodeURIComponent(number)}` : `participants/${id}`;
          await request(`/exams/${current.id}/${entry}`, { method: "DELETE" });
          if (current === selection) notice(`已撤销 ${label} 的报名。`);
          await refreshRoster(true);
        } catch (error) {
          if (id === null && error.code === "CONFLICT" && current === selection) {
            notice("报名状态已变化，请在刷新后的名单中再次撤销。", true);
            await refreshRoster(true).catch(report);
          } else {
            report(error);
          }
        } finally {
          remove.disabled = exam?.phase !== "scheduled";
        }
      });
      item.append(remove);
      enrollments.push(item);
    }
    const tableRow = node("tr");
    const runtime = row.runtime;
    const connection = runtime ? (runtime.connected ? "在线" : "离线") : "未连接过";
    const enrollment = row.enrolled ? (id === null ? "待绑定" : "已报名") : "已撤销";
    for (const value of [label, enrollment, connection,
      runtime ? (stages[runtime.execution] ?? runtime.execution) : "—", formatTime(runtime?.last_seen_at)]) {
      tableRow.append(node("td", value));
    }
    const detail = node("td");
    const open = node("button", "查看记录");
    open.disabled = !runtime;
    if (runtime) options.push(option(id, label));
    open.addEventListener("click", () => {
      selectView("evidence");
      picker.value = id;
      loadEvidence();
    });
    detail.append(open);
    tableRow.append(detail);
    tableRows.push(tableRow);
  }
  if (!tableRows.length) {
    const empty = node("tr");
    const cell = node("td", exam ? "暂无考生记录" : "请先选择考试");
    cell.colSpan = 6;
    empty.append(cell);
    tableRows.push(empty);
  }
  element("enrollments").replaceChildren(...(enrollments.length ? enrollments : [node("li", "暂无报名名单")]));
  element("student-rows").replaceChildren(...tableRows);
  for (const id of rosterForms) {
    const form = element(id);
    form.querySelector("button").disabled = !exam || form.hasAttribute("aria-busy");
  }
  picker.replaceChildren(...options);
  if (options.some((item) => item.value === previousStudent)) picker.value = previousStudent;
}

async function refreshRoster(force = false) {
  const current = selection;
  if (!current) return;
  if (current.pending) {
    if (force) current.repeat = true;
    return;
  }
  current.pending = true;
  try {
    const [detail, rows, studentEnrollments] = await Promise.all([
      request(`/exams/${current.id}`), request(`/exams/${current.id}/roster`),
      request(`/exams/${current.id}/student-enrollments`),
    ]);
    if (current !== selection) return;
    const exam = detail.summary;
    element("exam-summary").textContent = `${exam.title} · ${phases[exam.phase] ?? exam.phase} · ${formatTime(exam.start_at)} 至 ${formatTime(exam.end_at)} · ${detail.policy.fps} FPS / ${detail.policy.segment_duration_secs} 秒分片`;
    element("poll-status").textContent = `更新于 ${formatTime(Date.now())} · 每 5 秒刷新`;
    const key = JSON.stringify([exam.phase, rows, studentEnrollments]);
    if (key !== current.rendered) {
      renderRoster(rows, exam, studentEnrollments);
      current.rendered = key;
    }
  } catch (error) {
    if (current !== selection || error.name === "AbortError") return;
    element("poll-status").textContent = "刷新失败，显示上次成功读取的状态";
    throw error;
  } finally {
    current.pending = false;
    if (current === selection && current.repeat) {
      current.repeat = false;
      refreshRoster().catch(report);
    }
  }
}

function clearEvidence(message) {
  eventState = null;
  incidentState = null;
  for (const kind of ["event", "incident"]) {
    element(`${kind}-pagination`).hidden = true;
    element(`${kind}-refresh-status`).textContent = "";
  }
  element("event-sort-label").hidden = true;
  element("incidents").replaceChildren(node("li", message));
  element("events").replaceChildren(node("li", message));
  element("recording").textContent = message;
}

function evidenceIdentity(id, identities) {
  const identity = identities.get(id);
  const number = identity?.student_number ?? `账号 ${id}（学号未登记）`;
  return `${number} · ${identity?.nickname ?? "昵称待同步"}`;
}

async function loadEvidence({ keepPage = false } = {}) {
  const current = selection;
  const marker = {};
  evidenceRequest = marker;
  if (!current) return clearEvidence("请先选择考试");
  const id = element("student-select").value;
  const studentPath = `/exams/${current.id}/students/${id}`;
  const eventPath = `${studentPath}/events`;
  const incidentPath = `/exams/${current.id}/incidents/page`;
  const sort = element("event-sort").value;
  const keepEvents = keepPage && eventState?.path === eventPath && eventState.sort === sort;
  const keepIncidents = keepPage && incidentState?.path === incidentPath && incidentState.user === id;

  if (!keepIncidents) {
    incidentState = { path: incidentPath, user: id, cursors: [null], next: null, snapshot: null, followingLatest: true, identities: new Map() };
    element("incidents").replaceChildren(node("li", "正在加载…"));
  }
  loadIncidentPage();

  if (!keepEvents) {
    element("event-pagination").hidden = true;
    element("event-refresh-status").textContent = "";
    element("event-sort-label").hidden = !id;
    eventState = id ? { path: eventPath, sort, cursors: [null], next: null, snapshot: null, identity: evidenceIdentity(id, new Map()) } : null;
    element("events").replaceChildren(node("li", id ? "正在加载…" : "选择一位考生以查看事件"));
  }
  if (eventState) loadEventPage();

  if (!keepPage) element("recording").textContent = "正在加载…";
  try {
    const [recording, students] = await Promise.all([
      id ? request(`${studentPath}/recording`, { allowMissing: true }) : null,
      request(`/exams/${current.id}/student-identities`),
    ]);
    if (current !== selection || marker !== evidenceRequest) return;
    const identities = new Map(students.map((student) => [student.oj_user_id, student]));
    incidentState.identities = identities;
    for (const label of element("incidents").querySelectorAll("[data-user-id]")) {
      label.textContent = evidenceIdentity(label.dataset.userId, identities);
    }
    if (id && eventState?.path === eventPath) {
      eventState.identity = evidenceIdentity(id, identities);
      for (const label of element("events").querySelectorAll(".event-identity")) {
        label.textContent = eventState.identity;
      }
    }
    element("recording").textContent = recording ? `${recording.segment_count} 个分片 · SHA-256：${recording.merged_sha256}` : id ? "暂无录像摘要" : "选择一位考生以查看录像摘要";
  } catch (error) {
    if (current !== selection || marker !== evidenceRequest) return;
    element("recording").textContent = "读取失败，可点击刷新重试";
    report(error);
  }
}

function renderPageControls(kind, state, message) {
  const page = state.cursors.length;
  element(`${kind}-pagination`).hidden = !state.loaded;
  element(`${kind}-page-number`).textContent = `第 ${page} 页`;
  element(`${kind}-latest`).disabled = (page === 1 && state.followingLatest !== false) || state.navigating;
  element(`${kind}-newer`).disabled = page === 1 || state.navigating;
  element(`${kind}-older`).disabled = !state.next || state.navigating;
  element(`${kind}-refresh-status`).textContent = message;
}

function renderIncidents(items, state) {
  const rendered = items.map((item) => item.id).join(",");
  if (rendered === state.rendered) return;
  const rows = items.map((item) => {
    const entry = node("li", formatTime(item.occurred_at));
    const label = node("span", evidenceIdentity(item.oj_user_id, state.identities));
    label.dataset.userId = item.oj_user_id;
    const source = item.source === "server" ? "服务端" : "客户端";
    entry.append(" · ", label, ` · ${source} · ${item.kind}${item.detail ? ` · ${item.detail}` : ""}`);
    return entry;
  });
  element("incidents").replaceChildren(...(rows.length ? rows : [node("li", "暂无异常记录")]));
  state.rendered = rendered;
}

async function loadIncidentPage(cursors, automatic = false) {
  const state = incidentState;
  if (!state || state.navigating || (automatic && state.pending)) return;
  // A previous-page click keeps the snapshot even when it returns to page one.
  const target = cursors === null ? [null] : cursors ?? state.cursors;
  const followingLatest = cursors === null || (cursors === undefined && state.followingLatest);
  const snapshot = followingLatest ? null : state.snapshot;
  const marker = {};
  state.pending = marker;
  state.navigating = !automatic;
  if (!automatic) renderPageControls("incident", state, "正在加载异常记录…");
  let message = followingLatest ? "发生时间倒序 · 每 5 秒刷新" : "发生时间倒序 · 历史快照不自动刷新";
  try {
    const query = new URLSearchParams();
    if (state.user) query.set("oj_user_id", state.user);
    if (target.at(-1)) query.set("before", target.at(-1));
    if (snapshot !== null) query.set("snapshot", snapshot);
    const page = await request(`${state.path}?${query}`);
    if (state !== incidentState || marker !== state.pending) return;
    renderIncidents(page.items, state);
    state.cursors = target;
    state.next = page.next_before;
    state.snapshot = page.snapshot;
    state.followingLatest = followingLatest;
    state.loaded = true;
  } catch (error) {
    if (state !== incidentState || marker !== state.pending) return;
    message = state.loaded ? "刷新失败 · 保留上次结果" : "读取失败 · 可点击刷新重试";
    if (!state.loaded) element("incidents").replaceChildren(node("li", message));
  } finally {
    if (state === incidentState && marker === state.pending) {
      state.pending = null;
      state.navigating = false;
      renderPageControls("incident", state, message);
    }
  }
}

function renderEvents(items, automatic, identity) {
  const list = element("events");
  const retained = new Set(items.map((item) => item.seq));
  const outgoing = [...list.children].filter((entry) => !retained.has(entry.dataset.seq));
  if (automatic && outgoing.some((entry) => entry.querySelector("details[open]") || entry.contains(document.activeElement))) {
    return false;
  }
  if (!items.length) {
    if (list.firstElementChild?.textContent !== "暂无上报事件") {
      list.replaceChildren(node("li", "暂无上报事件"));
    }
    return true;
  }
  for (const entry of outgoing) entry.remove();
  const existing = new Map([...list.children].map((entry) => [entry.dataset.seq, entry]));
  let position = list.firstElementChild;
  for (const item of items) {
    if (existing.has(item.seq)) {
      position = existing.get(item.seq).nextElementSibling;
      continue;
    }
    const entry = node("li", `#${item.seq} · ${formatTime(item.received_at)}`);
    const label = node("span", identity);
    label.className = "event-identity";
    entry.dataset.seq = item.seq;
    const details = node("details");
    details.append(node("summary", item.event.kind), node("pre", JSON.stringify(item.event, null, 2)));
    entry.append(" · ", label, details);
    list.insertBefore(entry, position);
  }
  return true;
}

async function loadEventPage(cursors, automatic = false) {
  const state = eventState;
  if (!state || state.navigating || (automatic && state.pending)) return;
  const target = cursors ?? state.cursors;
  const before = target.at(-1);
  const marker = {};
  state.pending = marker;
  state.navigating = !automatic;
  const order = state.sort === "sequence" ? "事件序号倒序" : "接收时间倒序";
  const status = before ? `${order} · 历史页不自动刷新` : `${order} · 每 5 秒刷新`;
  if (!automatic) renderPageControls("event", state, "正在加载事件…");
  let message = status;
  try {
    const query = new URLSearchParams({ sort: state.sort });
    if (before) {
      query.set("before", before);
      query.set("snapshot", state.snapshot);
    }
    const page = await request(`${state.path}?${query}`);
    if (state !== eventState || marker !== state.pending) return;
    if (!renderEvents(page.items, automatic, state.identity)) {
      message = "有新事件 · 关闭展开详情或移开焦点后更新，也可手动刷新";
      return;
    }
    state.cursors = target;
    state.next = page.next_before;
    state.snapshot = page.snapshot;
    state.loaded = true;
  } catch (error) {
    if (state !== eventState || marker !== state.pending) return;
    message = state.loaded ? "刷新失败 · 保留上次结果" : "读取失败 · 可点击刷新重试";
    if (!state.loaded) element("events").replaceChildren(node("li", message));
  } finally {
    if (state === eventState && marker === state.pending) {
      state.pending = null;
      state.navigating = false;
      renderPageControls("event", state, message);
    }
  }
}

function handleForm(id, action) {
  element(id).addEventListener("submit", async (event) => {
    event.preventDefault();
    const form = event.currentTarget;
    const button = form.querySelector("button");
    if (button.disabled) return;
    button.disabled = true;
    form.setAttribute("aria-busy", "true");
    try {
      notice();
      await action(new FormData(form), form);
    } catch (error) {
      report(error);
    } finally {
      form.removeAttribute("aria-busy");
      button.disabled = rosterForms.includes(id) && !selection;
    }
  });
}

handleForm("login-form", async () => {
  session = { token: element("token").value.trim(), controller: new AbortController() };
  element("token").value = "";
  const active = session;
  try {
    const exams = await request("/exams");
    element("login").hidden = true;
    element("dashboard").hidden = false;
    element("logout").hidden = false;
    selectView("exams");
    showExams(exams);
    element("exam-select").focus();
  } catch (error) {
    if (active === session) resetSession();
    throw error;
  }
});

handleForm("create-form", async (fields, form) => {
  const start = new Date(fields.get("start"));
  const end = new Date(fields.get("end"));
  if (!(start < end)) throw new Error("结束时间必须晚于开考时间。");
  const result = await request("/exams", { method: "POST", data: {
    title: fields.get("title"), start_at: start.toISOString(), end_at: end.toISOString(),
    policy: { segment_duration_secs: Number(fields.get("duration")), fps: Number(fields.get("fps")) },
  } });
  form.reset();
  notice("考试已创建。");
  try {
    showExams(await request("/exams"), result.exam_id);
  } catch (error) {
    if (session && error.name !== "AbortError") {
      notice("考试已创建。列表刷新失败，请点击页面上的「刷新」重试。", true);
    }
  }
});

handleForm("import-form", async (fields, form) => {
  const current = selection;
  if (!current) return;
  const studentNumbers = fields.get("student_numbers").trim().split(/[\s,，]+/);
  if (studentNumbers.length > 1000 || studentNumbers.some((number) => !/^[0-9]{1,20}$/.test(number))) {
    throw new Error("请输入 1–1,000 个学号，每个学号为 1–20 位数字。");
  }
  const result = await request(`/exams/${current.id}/student-enrollments`, {
    method: "POST", data: { student_numbers: studentNumbers },
  });
  if (current !== selection) return;
  form.reset();
  notice(`已添加 ${result.count} 人，重复报名已跳过。`);
  await refreshRoster(true);
});

handleForm("roster-file-form", async (fields, form) => {
  const current = selection;
  if (!current) return;
  const file = fields.get("roster");
  const format = /\.(xlsx|csv)$/i.exec(file.name)?.[1].toLowerCase();
  if (!format) throw new Error(errorMessages.ROSTER_FILE_FORMAT);
  const result = await request(`/exams/${current.id}/student-enrollments/import/${format}`, {
    method: "POST", file,
  });
  if (current !== selection) return;
  form.reset();
  notice(`已从文件添加 ${result.count} 人，重复报名已跳过。`);
  await refreshRoster(true);
});

element("logout").addEventListener("click", resetSession);
element("refresh-dashboard").addEventListener("click", refreshDashboard);
element("exam-select").addEventListener("change", chooseExam);
element("student-select").addEventListener("change", () => loadEvidence());
element("refresh-evidence").addEventListener("click", () => loadEvidence({ keepPage: true }));
element("event-sort").addEventListener("change", () => loadEvidence({ keepPage: true }));
element("incident-latest").addEventListener("click", () => loadIncidentPage(null));
element("incident-newer").addEventListener("click", () => loadIncidentPage(incidentState.cursors.slice(0, -1)));
element("incident-older").addEventListener("click", () => loadIncidentPage([...incidentState.cursors, incidentState.next]));
element("event-latest").addEventListener("click", () => loadEventPage([null]));
element("event-newer").addEventListener("click", () => loadEventPage(eventState.cursors.slice(0, -1)));
element("event-older").addEventListener("click", () => loadEventPage([...eventState.cursors, eventState.next]));
for (const button of document.querySelectorAll("[data-view]")) {
  button.addEventListener("click", () => {
    if (button.dataset.view === view) return;
    selectView(button.dataset.view);
    if (view === "evidence") loadEvidence();
  });
}
setInterval(() => {
  if (document.hidden) return;
  if (selection) refreshRoster().catch(report);
  if (view === "evidence" && eventState?.cursors.length === 1) loadEventPage(undefined, true);
  if (view === "evidence" && incidentState?.followingLatest) loadIncidentPage(undefined, true);
}, 5000);
