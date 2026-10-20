(async () => {
  const steps = [];
  const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
  const el = id => document.querySelector(`[data-testid="${id}"]`);
  const need = (value, message) => { if (!value) throw new Error(message); };
  const wait = async (fn, message) => { for (let i = 0; i < 200; i++) { if (await fn()) return; await sleep(75); } throw new Error(message); };
  // Switch и Checkbox из Base UI — span: заблокированность у них в data-disabled, а не в .disabled
  const ready = id => el(id) && !el(id).matches(':disabled, [data-disabled], [aria-disabled=true]');
  const click = async id => { await wait(() => ready(id), `${id} not ready`); el(id).click(); await sleep(60); };
  const text = id => el(id)?.textContent || '';
  const pressed = id => el(id)?.getAttribute('aria-pressed') === 'true';
  const checked = id => el(id)?.getAttribute('aria-checked') === 'true';
  const toast = fragment => document.body.textContent.includes(fragment);
  // ввод как у человека: InputEvent с insertText, иначе Base UI примет событие за автозаполнение
  const type = (id, value) => {
    const node = el(id);
    const proto = node instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(node, value);
    node.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: value }));
  };
  const call = async (method, ...args) => JSON.parse(await Bridge.call(method, JSON.stringify(args)));
  const calls = async name => (await call('__smoke_features')).data.calls.filter(c => c[0] === name);
  const go = async (page, id) => { Pages.go(page); await wait(() => el(id), `${page} did not open`); };
  const closeDialog = async id => {
    document.querySelector(`[data-testid="${id}"] [data-slot="dialog-close"]`).click();
    await wait(() => !el(id), `${id} did not close`);
  };
  try {
    // --- стратегии: движок -------------------------------------------------------------
    await go('strategies', 'strat-engine');
    await wait(() => el('strat-tile-user-mine'), 'Strategy tiles missing');
    need(pressed('strat-engine-zapret2') && !pressed('strat-engine-zapret1'), 'zapret2 is not the default engine');
    need(el('strat-engine-note').dataset.installed === 'true', 'Installed engine shown as missing');
    need(text('strat-engine').includes('winws1') && text('strat-engine').includes('перевод'), 'Engine explanation missing');
    need(el('strat-tile-user-mine').dataset.custom === 'true' && el('strat-tile-user-mine').dataset.format === 'zapret1', 'Custom tile is not marked');
    need(text('strat-badge-custom-user-mine') === 'своя' && text('strat-badge-format-user-mine') === 'zapret1', 'Custom badges missing');
    need(!el('strat-badge-custom-general') && !el('strat-tile-general').dataset.custom, 'Built-in tile is marked as custom');
    need(!el('strat-tile-user-w2').disabled, 'Lua strategy is disabled on zapret2');
    steps.push({ name: 'Engine card and custom badges follow the state', ok: true });

    await click('strat-engine-zapret1');
    await wait(async () => (await calls('winws_set_engine')).length === 1, 'Engine switch did not call the backend');
    need(JSON.stringify((await calls('winws_set_engine'))[0]) === '["winws_set_engine","zapret1"]', 'Engine switch sent a wrong engine');
    await wait(() => el('strat-engine').dataset.engine === 'zapret1' && pressed('strat-engine-zapret1'), 'Engine did not switch');
    await wait(() => el('strat-tile-user-w2').dataset.runnable === 'false', 'Lua strategy stayed active on zapret1');
    need(el('strat-tile-user-w2').disabled, 'Lua strategy is not disabled on zapret1');
    need(el('strat-engine-note').dataset.installed === 'false' && text('strat-engine-note').includes('скачается'), 'Missing engine is not announced');
    el('strat-tile-user-w2').click(); await sleep(80);
    need(!el('strat-tile-user-w2').dataset.selected, 'Disabled strategy was picked');
    await click('strat-engine-zapret2');
    await wait(async () => (await calls('winws_set_engine')).length === 2, 'Switch back did not call the backend');
    await wait(() => el('strat-tile-user-w2') && !el('strat-tile-user-w2').disabled, 'Lua strategy stayed disabled on zapret2');
    steps.push({ name: 'Engine switch calls winws_set_engine and disables winws2 strategies on zapret1', ok: true });

    // --- стратегии: редактор ------------------------------------------------------------
    await click('strat-import');
    await wait(() => el('strat-edit') && el('strat-edit-import'), 'Import editor did not open');
    const bat = '@echo off\nwinws.exe --wf-tcp=443 --dpi-desync=fake';
    type('strat-edit-import-text', bat);
    await click('strat-edit-import-run');
    await wait(async () => (await calls('winws_strategy_import')).length === 1, 'Import did not call the backend');
    need((await calls('winws_strategy_import'))[0][1] === bat, 'Import sent a wrong text');
    await wait(() => el('strat-edit-text').value.includes('--wf-tcp=443'), 'Imported arguments missing');
    need(pressed('strat-edit-format-zapret1') && !el('strat-edit-import'), 'Import did not set the format or close the panel');
    type('strat-edit-name', 'Imported');
    await click('strat-edit-check-run');
    await wait(() => el('strat-edit-check')?.dataset.state === 'ok', 'Check result missing');
    need(text('strat-edit-check').includes('с переводом на zapret2'), 'Translated check is not announced');
    const check = (await calls('winws_strategy_check')).at(-1);
    need(check[1] === '--wf-tcp=443\n--dpi-desync=fake\n' && check[2] === 'zapret1' && check[3] === 'zapret2', `Check sent ${JSON.stringify(check)}`);
    type('strat-edit-text', '--bad-option=1\n');
    await wait(() => !el('strat-edit-check'), 'Editing kept a stale check result');
    await click('strat-edit-check-run');
    await wait(() => el('strat-edit-check')?.dataset.state === 'error', 'Failed check not shown');
    need(text('strat-edit-check').includes('unknown option'), 'Check message missing');
    type('strat-edit-text', 'not an argument\n');
    await click('strat-edit-save');
    await wait(() => el('strat-edit-error'), 'Save error not shown inline');
    need(el('strat-edit') && text('strat-edit-error').includes('--'), 'Save error text missing');
    type('strat-edit-desc', 'Imported desc');
    type('strat-edit-text', '--wf-tcp=443\n--dpi-desync=fake\n');
    await click('strat-edit-save');
    await wait(() => !el('strat-edit'), 'Editor stayed open after saving');
    const save = (await calls('winws_strategy_save')).at(-1);
    need(JSON.stringify(save) === JSON.stringify(['winws_strategy_save', null, 'Imported', 'Imported desc', 'zapret1', '--wf-tcp=443\n--dpi-desync=fake\n']), `Save sent ${JSON.stringify(save)}`);
    await wait(() => el('strat-tile-user-new1')?.dataset.selected === 'true', 'Saved strategy is not selected');
    steps.push({ name: 'Editor: import, check and save call the backend with the right arguments', ok: true });

    await click('strat-edit-open');
    await wait(() => el('strat-edit-name')?.value === 'Imported', 'Edit did not load the strategy');
    need((await calls('winws_strategy_get')).at(-1)[1] === 'user-new1', 'Edit loaded a wrong strategy');
    type('strat-edit-text', '--wf-tcp=443\n--warn\n');
    await click('strat-edit-save');
    await wait(() => !el('strat-edit'), 'Editor stayed open after saving a warning');
    need((await calls('winws_strategy_save')).at(-1)[1] === 'user-new1', 'Edit did not save into the same strategy');
    await wait(() => toast('с предупреждением') && toast('translation is not possible'), 'Save warning not shown');
    steps.push({ name: 'Editing saves into the same strategy and shows the warning as a notice', ok: true });

    await click('strat-delete');
    await wait(() => el('confirm-dialog'), 'Delete did not ask for confirmation');
    await click('confirm-cancel');
    await wait(() => !el('confirm-dialog'), 'Dialog stayed after cancel');
    need((await calls('winws_strategy_delete')).length === 0, 'Cancelled delete still deleted');
    await click('strat-delete');
    await wait(() => el('confirm-dialog'), 'Delete did not ask for confirmation');
    await click('confirm-ok');
    await wait(async () => (await calls('winws_strategy_delete')).length === 1, 'Delete did not call the backend');
    need((await calls('winws_strategy_delete'))[0][1] === 'user-new1', 'Delete sent a wrong id');
    await wait(() => !el('strat-tile-user-new1'), 'Deleted strategy stayed in the list');
    steps.push({ name: 'Delete asks for confirmation and removes only a custom strategy', ok: true });

    await click('strat-tile-general');
    await wait(() => el('strat-tile-general').dataset.selected === 'true', 'Built-in strategy not selected');
    need(!el('strat-edit-open') && !el('strat-delete'), 'Built-in strategy offers edit or delete');
    await click('strat-copy');
    await wait(() => el('strat-edit-name')?.value === 'General (копия)', 'Copy did not fill the name');
    need((await calls('winws_strategy_get')).at(-1)[1] === 'general', 'Copy loaded a wrong strategy');
    need(!el('strat-edit-delete') && el('strat-edit-text').value.includes('--dpi-desync=fake'), 'Copy is not a new strategy with the text');
    await closeDialog('strat-edit');
    steps.push({ name: 'Built-in strategy can only be copied', ok: true });

    // --- hosts: источники по ссылке ------------------------------------------------------
    await go('hosts', 'hosts-provider-url-own1');
    await wait(() => el('hosts-source'), 'Source panel missing');
    need(el('hosts-source').dataset.source === 'flowseal-hosts', 'Built-in source not selected first');
    need(el('hosts-fresh-flowseal-hosts').dataset.state === 'unknown' && text('hosts-fresh-flowseal-hosts').includes('не проверялся'), 'Unchecked badge');
    need(el('hosts-source-copy').dataset.copy === 'shipped', 'Shipped copy not marked');
    need(!el('hosts-source-delete'), 'Built-in source can be deleted');
    need(text('hosts-sources-hint').includes('включённый раньше'), 'Sources hint missing');
    need(!checked('hosts-source-auto') && text('hosts-source').includes('hosts может направить'), 'Auto update hint or default');
    await click('hosts-source-check');
    await wait(() => el('hosts-fresh-flowseal-hosts').dataset.state === 'changed', 'Changed badge missing');
    need(text('hosts-fresh-flowseal-hosts').includes('+2') && text('hosts-fresh-flowseal-hosts').includes('−0'), 'Changed counts missing');
    await click('hosts-source-update');
    await wait(() => toast('обновлён и применён'), 'Applied update not announced');
    await wait(() => el('hosts-fresh-flowseal-hosts').dataset.state === 'fresh', 'Updated source is not fresh');
    need(el('hosts-source-copy').dataset.copy === 'fresh', 'Downloaded copy not marked');
    need((await calls('hosts_source_update'))[0][1] === 'flowseal-hosts', 'Update sent a wrong id');
    steps.push({ name: 'Built-in source: check shows the difference, update applies it', ok: true });

    await click('hosts-provider-url-own1');
    await wait(() => el('hosts-source')?.dataset.source === 'url-own1', 'Own source not shown');
    need(el('hosts-fresh-url-own1').dataset.state === 'changed' && text('hosts-fresh-url-own1').includes('+3') && text('hosts-fresh-url-own1').includes('−1'), 'Changed badge of the own source');
    need(text('hosts-provider-url-own1').includes('https://example.com/own.hosts') && el('hosts-source-delete'), 'Own source row or delete button');
    await click('hosts-source-check');
    await wait(() => el('hosts-fresh-url-own1').dataset.state === 'fresh', 'Fresh badge missing');
    need((await calls('hosts_source_check')).at(-1)[1] === 'url-own1', 'Check sent a wrong id');
    await click('hosts-source-update');
    await wait(() => toast('Источник не включён'), 'Stored update not announced');
    await click('hosts-source-update');
    await wait(() => toast('записи не изменились'), 'Unchanged update not announced');
    await click('hosts-source-auto');
    await wait(async () => (await calls('hosts_source_set_auto')).length === 1, 'Auto update did not call the backend');
    need(JSON.stringify((await calls('hosts_source_set_auto'))[0]) === '["hosts_source_set_auto","url-own1",true]', 'Auto update sent wrong arguments');
    await wait(() => checked('hosts-source-auto'), 'Auto switch did not stay on');
    steps.push({ name: 'Own source: check, update outcomes and automatic update switch', ok: true });

    await click('hosts-add-source');
    await wait(() => el('hosts-add-dialog'), 'Add dialog did not open');
    need(!ready('hosts-add-submit'), 'Add is enabled without input');
    type('hosts-add-name', 'New source');
    type('hosts-add-url', 'http://insecure.example/hosts');
    await click('hosts-add-submit');
    await wait(() => el('hosts-add-error'), 'Add error not shown');
    need(text('hosts-add-error').includes('https://') && el('hosts-add-dialog'), 'Add error text or dialog');
    type('hosts-add-url', 'https://example.com/new.hosts');
    await wait(() => !el('hosts-add-error'), 'Editing kept the add error');
    await click('hosts-add-submit');
    await wait(() => !el('hosts-add-dialog'), 'Add dialog stayed open');
    const add = (await calls('hosts_source_add')).at(-1);
    need(JSON.stringify(add) === '["hosts_source_add","New source","https://example.com/new.hosts"]', `Add sent ${JSON.stringify(add)}`);
    await wait(() => el('hosts-provider-url-new1')?.dataset.state === 'selected', 'New source not selected');
    need(el('hosts-source').dataset.source === 'url-new1', 'New source panel missing');
    await click('hosts-source-delete');
    await wait(() => el('confirm-dialog'), 'Source delete did not ask for confirmation');
    await click('confirm-ok');
    await wait(() => !el('hosts-provider-url-new1'), 'Deleted source stayed in the list');
    need((await calls('hosts_delete_provider')).at(-1)[1] === 'url-new1', 'Delete sent a wrong id');
    steps.push({ name: 'Adding a source by link shows errors, selects the new one; delete asks for confirmation', ok: true });

    // --- проверки: жалобы ------------------------------------------------------------------
    await go('checks', 'checks-input');
    type('checks-input', 'dpi.example reg.example quiet.example');
    await sleep(50);
    await click('checks-run');
    await wait(() => el('checks-complaints-total-dpi.example') && el('checks-row-quiet.example')?.dataset.tone, 'Complaints missing');
    need(text('checks-complaints-total-dpi.example') === 'Жалоб за 14 дн.: 82', `Complaints total: ${text('checks-complaints-total-dpi.example')}`);
    need(el('checks-complaints-chart-dpi.example').querySelectorAll('rect').length === 14, 'Complaints chart bars');
    need(el('checks-complaints-dpi.example').dataset.dpi === 'true' && text('checks-complaints-dpi-dpi.example').includes('DPI'), 'DPI hint missing');
    need(text('checks-complaints-total-reg.example') === 'Жалоб за 14 дн.: 9' && !el('checks-complaints-dpi-reg.example'), 'Registry site shows the DPI hint');
    await wait(() => !el('checks-complaints-quiet.example'), 'Site without complaints shows them');
    steps.push({ name: 'RKN result shows the number of complaints, a chart and the DPI hint', ok: true });

    // --- «всегда напрямую» ----------------------------------------------------------------
    await go('lists', 'lists-direct-toggle');
    await click('lists-direct-toggle');
    await wait(() => el('lists-direct-russia-direct'), 'Always-direct lists missing');
    need(text('lists-direct-builtin').includes('russia-direct') && text('lists-direct-builtin').includes('russia-tld'), 'Built-in lists explanation');
    need(text('lists-direct-body').includes('ни прокси, ни hosts'), 'Shared-layer explanation');
    await click('lists-direct-russia-direct');
    await wait(async () => (await calls('proxy_set_direct_lists')).length === 1, 'Direct list did not call the backend');
    need(JSON.stringify((await calls('proxy_set_direct_lists'))[0][1]) === '["russia-direct"]', 'Direct list sent wrong names');
    await wait(() => checked('lists-direct-russia-direct'), 'Direct list not checked');
    await click('lists-direct-russia-tld');
    await wait(async () => (await calls('proxy_set_direct_lists')).length === 2, 'Second direct list did not call the backend');
    need(JSON.stringify((await calls('proxy_set_direct_lists'))[1][1]) === '["russia-direct","russia-tld"]', 'Second direct list sent wrong names');
    await wait(() => toast('не применено: hosts') && toast('Simulated apply failure'), 'Apply failure not shown as a warning');
    need(checked('lists-direct-russia-tld'), 'Apply failure reverted the saved choice');
    steps.push({ name: 'Lists page: always-direct calls proxy_set_direct_lists and shows apply errors', ok: true });

    await call('proxy_set_mode', 'split');
    await call('hub_refresh', ['proxy']);
    await go('proxy', 'proxy-direct');
    await wait(() => checked('proxy-direct-russia-direct') && checked('proxy-direct-russia-tld'), 'Proxy page shows another always-direct choice');
    need(text('proxy-direct').includes('ни прокси, ни hosts') && text('proxy-direct').includes('странице «Списки»'), 'Proxy card text');
    await click('proxy-direct-russia-direct');
    await wait(async () => (await calls('proxy_set_direct_lists')).length === 3, 'Proxy page did not call the backend');
    need(JSON.stringify((await calls('proxy_set_direct_lists'))[2][1]) === '["russia-tld"]', 'Proxy page sent wrong names');
    await go('lists', 'lists-direct-toggle');
    await click('lists-direct-toggle');
    await wait(() => el('lists-direct-russia-direct') && !checked('lists-direct-russia-direct') && checked('lists-direct-russia-tld'), 'Lists page does not follow the proxy page');
    steps.push({ name: 'Proxy and Lists pages share one always-direct choice', ok: true });
  } catch (error) {
    steps.push({ name: String(error), ok: false });
  }
  return JSON.stringify(steps);
})()
