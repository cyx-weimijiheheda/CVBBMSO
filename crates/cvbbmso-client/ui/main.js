const { core, event, window: tauriWindow } = window.__TAURI__;
const exitConfirmation = document.querySelector("#exit-confirmation");
const confirmExit = document.querySelector("#confirm-exit");
const exitError = document.querySelector("#exit-error");
let examView = null;
let exitBusy = false;
let exitFailure = null;

function renderExitConfirmation() {
  const execution = examView?.state.execution;
  const pending = execution === "recording" || execution === "finalizing";
  if (execution === "finished" && exitFailure === "reporting_pending") exitFailure = null;
  confirmExit.disabled = exitBusy || pending;
  exitError.textContent = execution === "finalizing" ? "正在合并录像并等待监考服务确认收尾，请耐心等待，暂时无法退出。"
    : pending || exitFailure === "reporting_pending" ? "开考后禁止中途退出客户端，请等考试结束并由监考服务确认收尾后再退出。"
    : exitFailure ? "退出操作未完成，请稍后重试。" : "";
  exitError.hidden = exitError.textContent === "";
}

await event.listen("confirm-exit", ({ payload }) => {
  if (!exitConfirmation.open) {
    exitFailure = null;
    exitConfirmation.showModal();
  }
  if (payload === "reporting_pending") exitFailure = payload;
  renderExitConfirmation();
});
confirmExit.addEventListener("click", async () => {
  exitBusy = true;
  exitFailure = null;
  renderExitConfirmation();
  try {
    await core.invoke("confirm_exit");
    exitConfirmation.close();
  } catch (error) {
    exitFailure = error === "reporting_pending" ? error : "failed";
  } finally {
    exitBusy = false;
    renderExitConfirmation();
  }
});
const preflight = document.querySelector("#vm-preflight");
const vmStatus = document.querySelector("#vm-status");
const vmDiagnostic = document.querySelector("#vm-diagnostic");
const vmRetry = document.querySelector("#vm-retry");
const studentControls = document.querySelector("#student-controls");
const admissionPanel = document.querySelector("#admission-panel");
const admissionStatus = document.querySelector("#admission-status");
const admissionRetry = document.querySelector("#admission-retry");
const admissionAuthorize = document.querySelector("#admission-authorize");
const admissionExit = document.querySelector("#admission-exit");
const admittedControls = document.querySelector("#admitted-controls");
let admissionRevision = 0;
let authorizationRequested = false;

const admissionErrors = new Map([
  ["elevation_required", "请以管理员身份启动客户端：请先关闭本窗口，用本人 Windows 账号在开始菜单右键 CVBBMSO，选择「以管理员身份运行」。"],
  ["macos_unsupported", "当前 macOS 版本过低，监考客户端需要 macOS 14 及以上版本。请升级系统或更换设备，如有疑问请联系监考老师。"],
  ["macos_untrusted_installation", "请将 CVBBMSO.app 拖入「应用程序」，推出磁盘映像（DMG）后，再从访达的「应用程序」中打开（切勿在 DMG 内直接打开）。"],
  ["macos_service_unavailable", "未能连接考试网络限制服务。请先退出客户端，再从「应用程序」重新打开 CVBBMSO。"],
  ["macos_network_restart_required", "网络检查未通过。请确认网络通畅并彻底关闭系统代理、VPN 及代理软件的 TUN 模式，退出客户端后再从「应用程序」重新打开 CVBBMSO。"],
  ["macos_authorization_required", "需要本机管理员授权以启用考试网络限制。请在弹出的系统窗口中输入本机管理员密码并点击「好」。"],
  ["macos_authorization_cancelled", "管理员授权已取消。请点击「重试管理员授权」并输入本机管理员密码确认。"],
  ["macos_authorization_failed", "管理员授权或考试网络限制启动失败。请点击「重试管理员授权」再试一次；若仍失败，请联系监考老师。"],
  ["macos_unsupported_pf_configuration", "当前系统防火墙（PF）配置存在冲突，无法启用考试网络限制。请关闭第三方防火墙后重试，或联系监考老师处理。"],
  ["macos_busy", "检测到已有另一个监考客户端正在运行（或尚未完全退出）。请先将其完全关闭，等待几秒后重试。"],
  ["monitor_unconfigured", "当前客户端未配置监考服务地址，无法参加考试。请联系监考老师获取正确的安装包。"],
  ["inspection_failed", "网络检查未能完成，请检查网络连接后点击「重试考试环境检查」。"],
  ["proxy_configured", "检测到系统代理已开启。请彻底关闭系统代理及代理软件后，点击「重试考试环境检查」。"],
  ["proxy_unknown", "无法读取系统代理设置，请点击「重试考试环境检查」；若仍失败，请联系监考老师。"],
  ["tunnel_configured", "检测到 VPN 或代理软件的 TUN 模式正在运行。请彻底关闭所有代理与 VPN 后，点击「重试考试环境检查」。"],
  ["tunnel_unknown", "无法检测 VPN 或代理软件状态，请点击「重试考试环境检查」；若仍失败，请联系监考老师。"],
  ["network_check_timeout", "网络环境检查响应超时，客户端正在自动重试，请保持客户端运行。"],
  ["monitor_unreachable", "无法连接监考服务器。请检查网络连接（并确认已关闭代理与 VPN）后，点击「重试考试环境检查」。"],
  ["guard_install_failed", "无法启用考试网络限制（可能被安全软件或防火墙拦截）。请点击「重试考试环境检查」，若仍失败请联系监考老师。"],
  ["guard_lost", "考试网络限制异常失效，客户端已结束当前考试会话。请联系监考老师后再重新启动客户端。"],
  ["screen_permission", "尚未获得录屏权限。请前往「系统设置 → 隐私与安全性 → 录屏与系统录音」打开 CVBBMSO 开关，再点击「重试考试环境检查」。"],
  ["screen_restart_required", "录屏权限已开启，需要重启客户端生效。请先退出客户端，再从「应用程序」重新打开 CVBBMSO。"],
  ["linux_authorization_failed", "Linux 管理员授权失败或已取消。请确认桌面认证代理已启动；Sway、Hyprland 等会话需要运行 polkit 认证代理。"],
  ["linux_tools_unavailable", "缺少 Linux 运行工具，请安装 pkexec、nftables、iproute2、GSettings 和 systemd。"],
  ["linux_services_unavailable", "考试网络恢复服务未运行，请确认使用 systemd 并重新安装客户端，检查 cvbbmso-egress-recover.timer。"],
  ["linux_screen_unavailable", "无法录制考试屏幕，请检查桌面环境与录屏权限后重试。"],
]);
const runtimeNetworkErrors = new Map([
  ["proxy_configured", "检测到系统代理已开启，请立即关闭系统代理及代理软件。"],
  ["tunnel_configured", "检测到 VPN 或代理软件的 TUN 模式正在运行，请立即彻底关闭。"],
]);
const cleanupErrorReasons = new Map([
  ["permission_denied", "权限不足"],
  ["worker_unavailable", "网络限制服务未响应"],
  ["platform", "系统网络配置异常"],
  ["io", "系统读写失败"],
  ["policy", "网络规则状态异常"],
  ["resolution", "网络地址解析失败"],
  ["macos_unsupported", "macOS 版本不受支持"],
  ["macos_untrusted_installation", "应用安装位置异常"],
  ["macos_service_unavailable", "未能连接系统网络限制服务"],
  ["macos_unsupported_pf_configuration", "系统防火墙（PF）配置冲突"],
  ["macos_busy", "另一客户端会话正在运行"],
]);
const restartRequired = new Set([
  "elevation_required", "monitor_unconfigured", "guard_lost", "screen_restart_required",
  "macos_unsupported", "macos_untrusted_installation", "macos_service_unavailable", "macos_network_restart_required",
]);
const authorizationReasons = new Set([
  "macos_authorization_required", "macos_authorization_cancelled", "macos_authorization_failed",
]);

async function authorizeEgress() {
  admissionAuthorize.disabled = true;
  try {
    await core.invoke("authorize_macos_egress");
  } catch {
    if (!admissionAuthorize.hidden) {
      admissionStatus.textContent = "未能弹出系统管理员授权框，请点击「重试管理员授权」再试；若仍无反应，请重启客户端。";
    }
  } finally {
    admissionAuthorize.disabled = false;
  }
}

async function refreshAdmission(retry = false) {
  const revision = ++admissionRevision;
  try {
    const result = await core.invoke("admission_status", { retry });
    if (revision !== admissionRevision) return;
    const ready = result.status === "ready";
    admittedControls.hidden = !ready;
    admissionPanel.hidden = ready;
    const needsAuthorization = result.status === "blocked" && authorizationReasons.has(result.reason);
    admissionAuthorize.hidden = !needsAuthorization;
    admissionRetry.hidden = result.status !== "blocked" || needsAuthorization || restartRequired.has(result.reason);
    const cleanupFailed = result.status === "cleanup_failed";
    admissionExit.hidden = !cleanupFailed
      && !(result.status === "blocked" && result.reason === "macos_network_restart_required");
    if (cleanupFailed) {
      preflight.hidden = true;
      studentControls.hidden = false;
      const reasonText = cleanupErrorReasons.get(result.reason.code) ?? "未知错误";
      const diagnostic = result.reason.diagnostic_saved
        ? "故障记录已保存为本地文件 egress-cleanup.json。"
        : "故障记录未能保存，请将上述错误代码告知监考老师。";
      admissionStatus.textContent =
        `退出时未能自动恢复网络限制，本机可能暂时无法正常上网。请联系监考老师协助恢复（原因：${reasonText}，代码：${result.reason.code}）。${diagnostic}`;
      return;
    }
    if (result.status === "exiting") {
      admissionStatus.textContent = "正在关闭客户端…";
    } else if (result.status === "authorizing") {
      admissionStatus.textContent = "正在等待管理员授权并启用考试网络限制。请在系统弹窗中输入本机管理员密码并点击「好」，完成或取消前请勿退出。";
    } else {
      admissionStatus.textContent = admissionErrors.get(result.reason) ?? "正在检查考试环境…";
    }
    if (result.status === "restricted") {
      admissionStatus.textContent = (runtimeNetworkErrors.get(result.reason) ?? admissionStatus.textContent)
        + " 关闭或恢复正常后将自动解除限制，进行中的考试与录像不受影响。";
    }
    if (result.reason === "macos_authorization_required" && !authorizationRequested) {
      authorizationRequested = true;
      void authorizeEgress();
    }
  } catch {
    if (revision !== admissionRevision) return;
    admissionPanel.hidden = false;
    admittedControls.hidden = true;
    admissionAuthorize.hidden = true;
    admissionStatus.textContent = "暂时无法读取考试环境检查状态，请稍候或重启客户端。";
  }
}

admissionRetry.addEventListener("click", () => refreshAdmission(true));
admissionAuthorize.addEventListener("click", authorizeEgress);
admissionExit.addEventListener("click", () => {
  tauriWindow.getCurrentWindow().close().catch(() => {
    admissionStatus.append(" 请手动点击窗口关闭按钮退出客户端。");
  });
});
const vmDiagnosticReasons = new Map([
  ["placeholder_identity", "本机系统未写入有效的设备厂商或型号（常见于部分组装机），无法自动核验（参考代码：placeholder_identity）。"],
  ["unrecognized_guest_identity", "检测到疑似虚拟化设备信息，无法确认为实体电脑，请联系监考老师（参考代码：unrecognized_guest_identity）。"],
  ["probe_unavailable", "本机缺少设备检查所需的系统组件，请联系监考老师（参考代码：probe_unavailable）。"],
  ["probe_failed", "读取本机硬件信息失败；若重试后仍失败，请联系监考老师（参考代码：probe_failed）。"],
  ["timed_out", "读取本机硬件信息超时，请稍候重试（参考代码：timed_out）。"],
  ["invalid_evidence", "读取到的本机设备信息不完整；若重试后仍失败，请联系监考老师（参考代码：invalid_evidence）。"],
  ["conflicting_evidence", "本机设备信息存在冲突，无法自动判断运行环境；若重试后仍失败，请联系监考老师（参考代码：conflicting_evidence）。"],
  ["interrupted", "设备检查被中断，请重新检查（参考代码：interrupted）。"],
]);

async function checkDevice(retry) {
  vmRetry.hidden = true;
  vmDiagnostic.hidden = true;
  vmStatus.textContent = "正在检查运行环境…";
  const result = await core.invoke("vm_preflight", { retry }).catch(() => ({ status: "unknown" }));
  if (result.status === "not_detected") {
    preflight.hidden = true;
    studentControls.hidden = false;
  } else if (result.status === "detected") {
    vmStatus.textContent = "检测到虚拟机，监考客户端不支持虚拟机。请更换实体电脑运行。";
  } else {
    vmStatus.textContent = result.reason === "placeholder_identity"
      ? "无法核验本机硬件型号，请联系监考老师处理。"
      : "设备检查未能完成，请点击「重试检查」。";
    if (result.reason) {
      vmDiagnostic.textContent = vmDiagnosticReasons.get(result.reason)
        ?? `设备检查出现未知异常，请联系监考老师（参考代码：${result.reason}）。`;
      vmDiagnostic.hidden = false;
    }
    vmRetry.hidden = false;
  }
}

vmRetry.addEventListener("click", () => checkDevice(true));
document.querySelector("#vm-quit").addEventListener("click", () => {
  tauriWindow.getCurrentWindow().close().catch(() => {
    vmStatus.textContent = "无法自动退出，请手动关闭客户端窗口。";
  });
});

const session = document.querySelector("#session");
const open = document.querySelector("#open");
const inspect = document.querySelector("#inspect");

async function submit(button, command) {
  button.disabled = true;
  try {
    await core.invoke(command);
  } catch (error) {
    session.textContent = typeof error === "string" ? error : "操作失败，请重试。";
  } finally {
    button.disabled = false;
  }
}

open.addEventListener("click", () => submit(open, "open_accoding"));

const refreshExams = document.querySelector("#refresh-exams");
const examStatus = document.querySelector("#exam-status");
const examList = document.querySelector("#exams");
const examFeedback = document.querySelector("#exam-session-feedback");
const currentExam = document.querySelector("#current-exam");
const examAlert = document.querySelector("#exam-alert");
const currentExamTitle = document.querySelector("#current-exam-title");
const currentExamStatus = document.querySelector("#current-exam-status");
const closeExam = document.querySelector("#close-exam");
const examListRefreshMs = 30_000;
let exams = [];
let examListTimer;
let examSelection = null;
let examBusy = false;
let examEventsReady = false;
let statusRevision = 0;

const examErrors = new Map([
  ["preflight_blocked", "请先等待设备检查通过后再继续操作。"],
  ["sign_in_required", "尚未登录或登录已过期。请先在 Accoding 窗口登录账号，再点击「刷新列表」。"],
  ["session_unreadable", "无法读取 Accoding 登录状态，请在 Accoding 窗口重新登录后点击「刷新列表」。"],
  ["monitor_unconfigured", "当前客户端未配置监考服务地址，请联系监考老师获取正确的安装包。"],
  ["connection_failed", "无法连接监考服务器，请检查网络连接（并确认已关闭代理与 VPN）后重试。"],
  ["service_unavailable", "监考服务器暂时繁忙，无法核验登录身份，请稍等几秒后重试。"],
  ["unexpected_response", "监考服务器返回数据异常，请稍后重试；若持续出现，请联系监考老师。"],
]);
const examSessionErrors = new Map([
  ["admission_unavailable", "考试环境检查尚未通过，请先按上方提示处理后再进入考试。"],
  ["session_busy", "当前已进入考试（或正在连接中），如需切换，请先退出当前考试。"],
  ["session_closed", "当前考试连接已关闭，请重新选择考试进入。"],
  ["not_enrolled", "监考服务未核验到本场考试的报名，请检查 Accoding 是否登录了本人已报名的账号。"],
  ["exam_ended", "本场考试已结束，无法再进入。"],
  ["storage_failed", "无法读写本机考试数据，请检查磁盘剩余空间，或联系监考老师。"],
  ["recording_failed", "无法准备本场考试的录屏功能，请检查磁盘空间与录屏权限，或联系监考老师。"],
  ["shutdown_failed", "考试连接已关闭，但本机考试记录保存失败，请勿删除本机文件，并联系监考老师。"],
  ["reporting_pending", "考试已开始或正在收尾上报，暂不可退出。请等待监考服务确认收尾后再退出当前考试。"],
]);
const protocolErrors = new Map([
  ["NOT_ENROLLED", "未核验到本场考试报名，请确认 Accoding 已登录本人账号（NOT_ENROLLED）"],
  ["EXAM_NOT_FOUND", "未找到本场考试信息，请联系监考老师（EXAM_NOT_FOUND）"],
  ["ACCODING_UNAVAILABLE", "Accoding 身份核验服务暂时不可用，请稍候或点击「检查会话」重试（ACCODING_UNAVAILABLE）"],
  ["RECORDING_START_FAILED", "录屏启动失败，客户端正在自动重试；若持续异常请联系监考老师（RECORDING_START_FAILED）"],
  ["RECORDING_FINISH_FAILED", "录像合并或保存失败，请保持客户端运行并联系监考老师（RECORDING_FINISH_FAILED）"],
]);
const executionStates = new Map([
  ["ready", "等待开始"],
  ["recording", "考试中"],
  ["finalizing", "正在收尾"],
]);
const recordingStates = new Map([
  ["idle", "待命"],
  ["capturing", "录制中"],
  ["finalizing", "正在收尾"],
  ["complete", "已完成"],
  ["failed", "失败"],
]);
const examPhases = new Map([
  ["scheduled", "未开始"],
  ["running", "进行中"],
  ["ended", "已结束"],
]);
const examTime = new Intl.DateTimeFormat("zh-CN", {
  year: "numeric",
  month: "numeric",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  timeZoneName: "short",
});

function renderTime(timestamp) {
  const time = document.createElement("time");
  time.dateTime = timestamp;
  time.textContent = examTime.format(new Date(timestamp));
  return time;
}

function renderExamEntry(button) {
  const entered = button.dataset.examId === examView?.exam_id;
  button.textContent = entered ? "已进入" : "进入考试";
  button.disabled = !examEventsReady || examBusy || examView !== null;
}

function renderExam(exam) {
  const item = document.createElement("li");
  const title = document.createElement("h3");
  title.textContent = exam.title;
  const phase = document.createElement("span");
  phase.className = "exam-phase";
  phase.textContent = examPhases.get(exam.phase);
  const times = document.createElement("p");
  times.append(renderTime(exam.start_at), " 至 ", renderTime(exam.end_at));
  const enter = document.createElement("button");
  enter.type = "button";
  enter.className = "open-exam";
  enter.dataset.examId = exam.id;
  renderExamEntry(enter);
  enter.addEventListener("click", () => changeExamSession(exam));
  item.append(title, phase, times, enter);
  return item;
}

function canOpenExam(exam) {
  return exam.phase !== "ended";
}

function renderExamList() {
  const rows = document.createDocumentFragment();
  let count = 0;
  for (const exam of exams) {
    if (!canOpenExam(exam)) continue;
    rows.append(renderExam(exam));
    count++;
  }
  examList.replaceChildren(rows);
  examStatus.textContent = count > 0 ? `已加载 ${count} 场考试。`
    : exams.length > 0 ? "暂无可参加的考试。" : "已登录，暂无报名考试。";
}

function renderExamSession() {
  for (const button of examList.querySelectorAll(".open-exam")) {
    renderExamEntry(button);
  }
  closeExam.disabled = examBusy;
  if (exitConfirmation.open) renderExitConfirmation();
  currentExam.hidden = examView === null;
  examAlert.hidden = true;
  const needsSignIn = examView?.state.execution !== "finished"
    && examView?.last_error_code === "ACCODING_AUTH_EXPIRED";
  open.textContent = needsSignIn ? "重新登录 Accoding" : "打开 Accoding";
  if (!examView) {
    currentExamTitle.textContent = "";
    currentExamStatus.textContent = "";
    return;
  }
  const { exam_id, connected, state, last_error_code } = examView;
  const finished = state.execution === "finished";
  if (finished && examFeedback.textContent === examSessionErrors.get("reporting_pending")) {
    examFeedback.textContent = "";
  }
  const alerts = [];
  if (!connected && state.execution !== "finished") {
    alerts.push("监考连接已断开，正在自动重连。请勿关闭客户端，继续正常答题。");
  }
  if (state.recording === "failed") {
    alerts.push(state.execution === "recording"
      ? "录屏暂时中断，正在自动尝试恢复。请保持客户端运行。"
      : "录像收尾异常，请保持客户端运行并联系监考老师。");
  }
  examAlert.textContent = alerts.join(" ");
  examAlert.hidden = alerts.length === 0;
  const exam = examSelection?.id === exam_id ? examSelection : exams.find(({ id }) => id === exam_id);
  currentExamTitle.textContent = exam?.title ?? exam_id;
  const status = finished
    ? ["考试已结束", state.recording === "complete" ? "录像已保存" : "录像收尾失败", "请等待监考老师指示后再关闭客户端。"]
    : [executionStates.get(state.execution), `录像${recordingStates.get(state.recording)}`,
      connected ? "已连接监考服务" : "正在重连监考服务"];
  if (state.execution === "finalizing") status.push("考试时间已结束，正在等待监考服务确认收尾。");
  if (needsSignIn) {
    status.push("Accoding 登录已过期，请点击上方「重新登录 Accoding」并用同一账号重新登录（ACCODING_AUTH_EXPIRED）");
  } else if (last_error_code) {
    if (last_error_code === "INTERNAL_ERROR") {
      status.push(
        connected
          ? "监考服务或本地保存出现异常，请保持客户端运行并留意状态（INTERNAL_ERROR）"
          : "身份核验或连接出现异常，可点击「检查会话」重试；若持续出现请联系监考老师（INTERNAL_ERROR）",
      );
    } else {
      status.push(
        protocolErrors.get(last_error_code)
          ?? `与监考服务通信异常，请保持客户端运行，必要时联系监考老师（${last_error_code}）`,
      );
    }
  }
  currentExamStatus.textContent = status.join(" · ");
}

async function refreshExamSession() {
  if (examBusy) return;
  const revision = ++statusRevision;
  try {
    const view = await core.invoke("get_exam_status");
    if (revision === statusRevision) {
      examView = view;
      renderExamSession();
    }
  } catch {
    if (revision === statusRevision && !examFeedback.textContent) {
      examFeedback.textContent = "暂时无法刷新考试状态，请保持客户端运行。";
    }
  }
}

async function changeExamSession(exam) {
  if (examBusy || (exam && examView) || (!exam && !examView)) return;
  if (exam && !canOpenExam(exam)) {
    renderExamList();
    examFeedback.textContent = "本场考试已结束，无法进入。";
    return;
  }
  examBusy = true;
  ++statusRevision;
  renderExamSession();
  examFeedback.textContent = exam ? "正在连接考试…" : "正在退出考试…";
  try {
    if (exam) {
      examSelection = exam;
      await core.invoke("open_exam", { exam_id: exam.id });
    } else {
      await core.invoke("close_exam");
      examView = null;
      examSelection = null;
    }
    examFeedback.textContent = "";
  } catch (error) {
    if (exam && error === "exam_ended") {
      exams = exams.filter(({ id }) => id !== exam.id);
      renderExamList();
    }
    examFeedback.textContent = examSessionErrors.get(error) ?? examErrors.get(error) ?? "操作未成功，请稍后重试；若仍失败，请联系监考老师。";
  } finally {
    examBusy = false;
    await refreshExamSession();
    renderExamSession();
  }
}

closeExam.addEventListener("click", () => changeExamSession(null));

async function refreshExamList(manual) {
  if (refreshExams.disabled) return;
  refreshExams.disabled = true;
  clearTimeout(examListTimer);
  if (manual) {
    exams = [];
    examList.replaceChildren();
    examList.setAttribute("aria-busy", "true");
    examStatus.textContent = "正在加载报名列表…";
  }
  try {
    exams = await core.invoke("list_exams");
    renderExamList();
  } catch (error) {
    if (manual) examStatus.textContent = examErrors.get(error) ?? "加载报名列表失败，请稍后重试。";
  } finally {
    examList.removeAttribute("aria-busy");
    refreshExams.textContent = "刷新列表";
    refreshExams.disabled = false;
    if (exams.some(canOpenExam)) {
      examListTimer = setTimeout(() => refreshExamList(false), examListRefreshMs);
    }
  }
}
refreshExams.addEventListener("click", () => refreshExamList(true));
refreshExams.disabled = false;
void checkDevice(false);

try {
  await event.listen("accoding-session", ({ payload }) => {
    session.textContent = payload === "cookie_available"
      ? "已读取 Accoding 会话。"
      : "尚未检测到登录状态。请先在 Accoding 窗口完成登录，再点击「检查会话」。";
  });
  inspect.addEventListener("click", () => submit(inspect, "inspect_session"));
  inspect.disabled = false;
} catch {
  session.textContent = "登录状态检查初始化失败，请重启客户端。";
}

try {
  // Treat events as notifications. A WebView may deliver an already queued
  // event after closing or reopening the same exam.
  await event.listen("cvbbmso-status", refreshExamSession);
  examEventsReady = true;
  await refreshExamSession();
} catch {
  examFeedback.textContent = "考试状态同步初始化失败，请重启客户端。";
}
renderExamSession();
// The native snapshot remains authoritative when a WebView event goes undelivered.
setInterval(() => {
  if (examView !== null && examView.state.execution !== "finished") void refreshExamSession();
}, 3000);

try {
  await event.listen("admission-status", () => refreshAdmission());
} finally {
  await refreshAdmission();
}
