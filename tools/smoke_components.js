(async () => {
  const steps = [];
  const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
  const el = id => document.querySelector(`[data-testid="${id}"]`);
  const need = (value, message) => { if (!value) throw new Error(message); };
  const wait = async (fn, message) => { for (let i = 0; i < 200; i++) { if (await fn()) return; await sleep(75); } throw new Error(message); };
  const ready = id => el(id) && !el(id).matches(':disabled, [data-disabled], [aria-disabled=true]');
  const click = async id => { await wait(() => ready(id), `${id} not ready`); el(id).click(); await sleep(60); };
  const text = id => el(id)?.textContent || "";
  const state = id => el(id)?.dataset.state;
  const call = async (method, ...args) => JSON.parse(await Bridge.call(method, JSON.stringify(args)));
  const smoke = async action => (await call("__smoke_components", action)).data;
  const installs = async () => (await smoke("state")).calls.filter(c => c[0] === "install");
  try {
    Pages.go("settings");
    await wait(() => el("settings-tab-updates"), "Settings did not open");
    el("settings-tab-updates").click();
    await wait(() => el("settings-comp-singbox") && el("settings-comp-winws") && el("settings-comp-tgproxy"), "Component rows missing");
    need(state("settings-comp-status-singbox") === "missing" && text("settings-comp-status-singbox").includes("Не установлен"), "Missing badge");
    need(state("settings-comp-status-winws") === "update" && text("settings-comp-status-winws").includes("Доступно v1.0.6"), "Update badge");
    need(state("settings-comp-status-tgproxy") === "custom" && text("settings-comp-status-tgproxy").includes("Своя сборка"), "Custom build badge");
    need(text("settings-comp-version-winws").includes("v1.0.5.1"), "Installed version missing");
    need(text("settings-comp-pinned-winws").includes("v1.0.5.2"), "Pinned note missing");
    need(!el("settings-comp-pinned-tgproxy"), "Pinned note shown for a pinned version");
    need(el("settings-comp-install-singbox") && !el("settings-comp-install-winws"), "Download button does not follow presence");
    need(el("settings-comp-update-winws") && !el("settings-comp-update-tgproxy"), "Update button does not follow update");
    need(el("settings-comp-reinstall-winws") && !el("settings-comp-reinstall-singbox"), "Reinstall button does not follow presence");
    need(el("settings-comp-update-all"), "Update all is missing");
    need(text("settings-comp-checked").includes("Ещё не сверялось"), "Unchecked card shows a time");
    if (el("settings-sources")) need(text("settings-sources").includes("Исходники"), "Sources card was not renamed");
    steps.push({ name: "Badges and buttons follow the component state", ok: true });

    await smoke("hold");
    await click("settings-comp-install-singbox");
    await wait(() => state("settings-comp-status-singbox") === "downloading", "Download did not start");
    await wait(() => text("settings-comp-status-singbox").includes("50%"), "Progress is not shown");
    need(el("settings-comp-install-singbox").disabled, "Download button is not blocked while downloading");
    need(JSON.stringify(await installs()) === '[["install","singbox","pinned"]]', "Download did not request the pinned version");
    await smoke("release");
    await wait(() => state("settings-comp-status-singbox") === "latest", "Installed component is not marked up to date");
    need(text("settings-comp-version-singbox").includes("v1.14.3") && !el("settings-comp-install-singbox"), "Installed version missing");
    steps.push({ name: "Download installs the pinned version and shows progress", ok: true });

    await click("settings-comp-update-winws");
    await wait(() => el("confirm-dialog"), "Update did not ask for confirmation");
    await click("confirm-cancel");
    await wait(() => !el("confirm-dialog"), "Dialog stayed after cancel");
    need((await installs()).length === 1, "Cancelled update still installed");
    await click("settings-comp-update-winws");
    await wait(() => el("confirm-dialog"), "Update did not ask for confirmation");
    await click("confirm-ok");
    await wait(async () => (await installs()).length === 2, "Update did not call install");
    need(JSON.stringify((await installs())[1]) === '["install","winws","latest"]', "Update did not request the latest version");
    await wait(() => state("settings-comp-status-winws") === "installed" || state("settings-comp-status-winws") === "latest", "Updated component stayed in update state");
    need(text("settings-comp-version-winws").includes("v1.0.6") && !el("settings-comp-update-winws"), "Updated version missing");
    need(!el("settings-comp-update-all"), "Update all stayed without updates");
    steps.push({ name: "Update asks for confirmation and installs the latest release", ok: true });

    await click("settings-comp-reinstall-tgproxy");
    await wait(async () => (await installs()).length === 3, "Reinstall did not call install");
    need(JSON.stringify((await installs())[2]) === '["install","tgproxy","pinned"]', "Reinstall did not request the pinned version");
    steps.push({ name: "Reinstall puts the pinned version back", ok: true });

    await click("settings-comp-check");
    await wait(() => !text("settings-comp-checked").includes("Ещё не сверялось"), "Check time did not appear");
    need((await smoke("state")).calls.some(c => c[0] === "check" && c[1] === null), "Check did not call the backend for all components");
    await wait(() => text("settings-comp-tgproxy").includes("offline"), "Check error is not shown");
    steps.push({ name: "Check shows the time and per-component errors", ok: true });

    await click("settings-comp-link-winws");
    await wait(async () => (await smoke("state")).opened.length === 1, "Component link did not open");
    steps.push({ name: "Component name opens the repository", ok: true });
  } catch (error) {
    steps.push({ name: String(error), ok: false });
  } finally {
    await smoke("release");
    el("settings-components")?.scrollIntoView(); // снимок покажет таблицу
    await sleep(150);
  }
  return JSON.stringify(steps);
})()
