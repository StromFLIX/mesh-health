const states = {
  ok: { title: 'All good', text: 'All checks are within their configured limits.', label: 'Operational', icon: 'check' },
  degraded: { title: 'Degraded', text: 'One or more checks need attention.', label: 'Degraded', icon: 'warning' },
  down: { title: 'Down', text: 'One or more checks failed.', label: 'Down', icon: 'down' },
  unknown: { title: 'Status unconfirmed', text: 'Some readings are missing or stale.', label: 'Unconfirmed', icon: 'unknown' },
};

const units = {
  cpu: '%', memory: '%', temperature: '°C', fan: ' RPM', disk_space: '%',
  disk_io: '%', download: ' Mbps', upload: ' Mbps', dns: ' ms', application: ' ms',
};
const scopeLabels = { server: 'Server issue', application: 'Application issue', reporting: 'Reporting issue' };
const icons = {
  check: 'M20 11v1a8 8 0 1 1-4.7-7.3M20 5l-8.7 8.7-3-3',
  warning: 'M10.3 4.7 3.1 17.4a1.6 1.6 0 0 0 1.4 2.4h15a1.6 1.6 0 0 0 1.4-2.4L13.7 4.7a2 2 0 0 0-3.4 0ZM12 9v4m0 3h.01',
  unknown: 'M12 21a9 9 0 1 1 0-18 9 9 0 0 1 0 18Zm-2.4-11.3a2.45 2.45 0 1 1 3.8 2c-.9.55-1.4 1.1-1.4 1.9m0 3.25h.01',
  down: 'M12 21a9 9 0 1 1 0-18 9 9 0 0 1 0 18ZM9 9l6 6m0-6-6 6',
  arrow: 'M4.5 12h14m-5-5 5 5-5 5',
  chevron: 'm9 6 6 6-6 6',
};
const buckets = {
  o: { label: 'Up', state: 'ok', marks: [[1, 16]] },
  w: { label: 'Degraded', state: 'degraded', marks: [[4, 10]] },
  x: { label: 'Down', state: 'down', marks: [[1, 6], [11, 6]] },
  '?': { label: 'Unconfirmed', state: 'unknown', marks: [[12, 5]] },
  '.': { label: 'No samples', state: 'unknown', marks: [[12, 5]] },
};

const $ = id => document.getElementById(id);
const svgNode = tag => document.createElementNS('http://www.w3.org/2000/svg', tag);
const demo = document.body.dataset.mode === 'demo';
const number = new Intl.NumberFormat('en', { maximumFractionDigits: 1 });
const zone = demo ? { timeZone: 'UTC' } : {};
const clock = new Intl.DateTimeFormat('en-GB', {
  hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23', ...zone,
});
const intervalTime = new Intl.DateTimeFormat('en-GB', {
  year: 'numeric', month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit', hourCycle: 'h23', ...zone,
});
const appId = (server, check) => `app-${server}:${check}`;
const groupHeadingId = (server, application) => `application-${server}:${application}`;
const cards = new Map();
const charts = new WeakMap();
let refreshSeconds = 5;
let shownIssues;
let shownIncidents;
let shownInvestigation;
let investigationTargets = [];
let recentIncidents = [];
let selection;
const incidentTime = new Intl.DateTimeFormat('en-GB', {
  day: 'numeric', month: 'short', year: 'numeric', hour: '2-digit', minute: '2-digit',
  second: '2-digit', timeZone: 'UTC', hourCycle: 'h23',
});

function element(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined && text !== null) node.textContent = text;
  return node;
}

function icon(name, className) {
  const svg = svgNode('svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  if (className) svg.setAttribute('class', className);
  const path = svgNode('path');
  path.setAttribute('d', icons[name]);
  path.setAttribute('fill', 'none');
  path.setAttribute('stroke', 'currentColor');
  path.setAttribute('stroke-width', '1.65');
  path.setAttribute('stroke-linecap', 'round');
  path.setAttribute('stroke-linejoin', 'round');
  svg.append(path);
  return svg;
}

function stateOf(health) {
  return Object.hasOwn(states, health) ? health : 'unknown';
}

function dot() {
  const node = element('span', 'dot');
  node.setAttribute('aria-hidden', 'true');
  return node;
}

function badge(health, label) {
  const state = stateOf(health);
  const node = element('span', 'badge');
  node.dataset.state = state;
  node.append(dot(), element('span', null, label ?? states[state].label));
  return node;
}

function formatValue(check) {
  if (!Number.isFinite(check.value)) return '—';
  const scaled = check.kind === 'application' || check.kind === 'fan' ? Math.round(check.value) : check.value;
  return `${number.format(scaled)}${units[check.kind] ?? ''}`;
}

function issueRow(issue) {
  const item = element('li', 'issue');
  const hasServer = Boolean(issue.server_id);
  const row = element(hasServer ? 'a' : 'div', hasServer ? 'issue-link' : 'issue-static');
  if (hasServer) {
    const target = issue.scope === 'application' && issue.check_id
      ? appId(issue.server_id, issue.check_id) : `server-${issue.server_id}`;
    row.href = `#${target}`;
    row.dataset.issue = JSON.stringify([issue.server_id, issue.scope, issue.check_id ?? issue.title]);
  }
  const state = stateOf(issue.health);
  row.dataset.state = state;
  const copy = element('div');
  const label = element('div', 'issue-label');
  label.append(element('span', 'issue-scope', scopeLabels[issue.scope] ?? 'Status issue'),
    element('strong', 'issue-title', issue.title));
  copy.append(label, element('p', 'issue-detail', issue.detail));
  row.append(icon(states[state].icon, 'issue-icon'), copy);
  if (hasServer) row.append(icon('arrow', 'issue-arrow'));
  item.append(row);
  return item;
}

function renderIssues(issues, health, empty) {
  const key = JSON.stringify([issues, health, empty]);
  if (key === shownIssues) return;
  shownIssues = key;
  const container = $('issues-body');
  const focusedIssue = container.contains(document.activeElement) ? document.activeElement.dataset.issue : null;
  const count = $('issue-count');
  count.hidden = health === 'unknown' && issues.length === 0;
  count.textContent = issues.length;
  count.setAttribute('aria-label', `${issues.length} current ${issues.length === 1 ? 'issue' : 'issues'}`);
  if (issues.length) {
    const scroll = container.firstElementChild?.scrollTop;
    const list = element('ul', 'issue-list');
    list.append(...issues.map(issueRow));
    container.replaceChildren(list);
    if (scroll) list.scrollTop = scroll;
  } else if (health === 'ok') {
    const note = element('p', 'clear-note');
    note.append(icon('check'), 'No open issues');
    container.replaceChildren(note);
  } else {
    container.replaceChildren(element('p', 'issue-empty', empty));
  }
  if (focusedIssue) {
    const match = [...container.querySelectorAll('a[data-issue]')].find(link => link.dataset.issue === focusedIssue);
    if (match) match.focus({ preventScroll: true });
    else {
      $('issues-heading').tabIndex = -1;
      $('issues-heading').focus({ preventScroll: true });
    }
  }
}

function incidentStamp(label, ms) {
  const date = new Date(ms);
  const time = element('time', null, incidentTime.format(date));
  time.dateTime = date.toISOString();
  const wrap = element('span');
  wrap.append(`${label} `, time);
  return wrap;
}

function incidentRow(incident) {
  const { server_id: server, check_id: check, first_seen_at_ms: first, recovered_at_ms: recovery } = incident;
  const item = element('li', 'incident');
  const state = incident.health === 'down' ? 'down' : 'degraded';
  item.dataset.state = state;
  const title = element('h3');
  const target = $(incident.target_id) ?? $(appId(server, check)) ?? $(`server-${server}`);
  const affected = incident.affected_checks ?? [];
  const label = affected.length > 1 ? targetLabel(target) || incident.title : incident.title;
  if (target) {
    const link = element('a', 'incident-detail-link', label);
    link.href = `#${target.id}`;
    link.dataset.incident = JSON.stringify([server, check, recovery]);
    title.append(link);
  } else {
    title.textContent = label;
  }
  const times = element('div', 'incident-meta');
  times.append(incidentStamp('First seen', first), incidentStamp('Recovered', recovery));
  const copy = element('div');
  const heading = element('div', 'incident-label');
  heading.append(title, element('span', 'incident-state', states[state].label));
  if (Number.isSafeInteger(incident.occurrences) && incident.occurrences > 1) {
    heading.append(element('span', 'incident-occurrences', `${incident.occurrences} occurrences`));
  }
  copy.append(heading, times);
  if (affected.length > 1) copy.append(element('p', 'incident-description', `Affected checks: ${affected.join(', ')}`));
  if (incident.detail) copy.append(element('p', 'incident-description', incident.detail));
  item.append(icon(states[state].icon, 'issue-icon'), copy);
  return item;
}

function setIncidentExpansion(expanded) {
  const rows = [...$('incident-list').children];
  const more = $('incident-more');
  rows.forEach((row, i) => { row.hidden = i > 1 && !expanded; });
  more.hidden = rows.length <= 2;
  more.setAttribute('aria-expanded', String(expanded && !more.hidden));
  if (!more.hidden) {
    const older = rows.length - 2;
    more.replaceChildren(expanded ? 'Show fewer incidents' : `Show ${older} older ${older === 1 ? 'incident' : 'incidents'}`, icon('chevron'));
  }
}

function renderIncidents(history) {
  const list = $('incident-list');
  const more = $('incident-more');
  const incidents = history?.incidents ?? [];
  recentIncidents = incidents;
  renderInvestigation();
  const key = JSON.stringify([history, incidents.map(({ target_id: target, server_id: server, check_id: check }) =>
    $(target)?.id ?? $(appId(server, check))?.id ?? $(`server-${server}`)?.id)]);
  if (shownIncidents === key) return;
  shownIncidents = key;
  const focused = document.activeElement;
  const focusInSection = list.contains(focused) || focused === more;
  const focusedKey = focused.dataset.incident;
  $('incidents-window').textContent = history
    ? `Last ${history.window_days} ${history.window_days === 1 ? 'day' : 'days'} · UTC` : '';
  $('incidents-note').hidden = incidents.length > 0;
  $('incidents-note').textContent = history ? 'No recovered incidents recorded in this window.' : 'Incident history is unavailable.';
  list.hidden = incidents.length === 0;
  list.replaceChildren(...incidents.map(incidentRow));
  setIncidentExpansion(more.getAttribute('aria-expanded') === 'true');
  if (focusInSection) {
    const replacement = [...list.querySelectorAll('a')].find(a => a.dataset.incident === focusedKey && !a.closest('[hidden]'));
    (replacement ?? (more.hidden ? $('incidents-heading') : more)).focus({ preventScroll: true });
  }
}

async function pollIncidents() {
  try {
    const response = await fetch(new URL('../api/v1/incidents', import.meta.url), {
      cache: 'no-store', credentials: 'same-origin', signal: AbortSignal.timeout(4500),
    });
    if (!response.ok) throw new Error('Incident history request failed');
    const history = await response.json();
    if (!Number.isInteger(history.window_days) || !Array.isArray(history.incidents)) throw new Error('Invalid incident history');
    renderIncidents(history);
  } catch {
    renderIncidents(null);
  } finally {
    // Incident history does not need to be rebuilt on every fleet refresh.
    setTimeout(pollIncidents, 60_000);
  }
}

function targetLabel(target) {
  if (!target) return '';
  if (target.id === 'fleet-heading') return 'Fleet overview';
  const server = target.closest('.server')?.querySelector('.server-identity h3')?.textContent;
  const app = target.matches('.app-group-title') ? target.textContent : target.querySelector('.app-name')?.textContent;
  return [server, app].filter(Boolean).join(' · ');
}

function qrImage(url) {
  const code = window.qrcode(0, 'M');
  code.addData(url);
  code.make();
  const size = code.getModuleCount();
  const svg = svgNode('svg');
  svg.setAttribute('viewBox', `-4 -4 ${size + 8} ${size + 8}`);
  svg.setAttribute('aria-hidden', 'true');
  const path = svgNode('path');
  const marks = [];
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      if (code.isDark(y, x)) marks.push(`M${x} ${y}h1v1h-1z`);
    }
  }
  path.setAttribute('d', marks.join(''));
  svg.append(path);
  return svg;
}

function renderInvestigation() {
  const targets = new Set(investigationTargets);
  if (!targets.size) {
    for (const incident of recentIncidents.slice(0, 3)) {
      const target = $(incident.target_id) ?? $(appId(incident.server_id, incident.check_id)) ?? $(`server-${incident.server_id}`);
      if (target) targets.add(target.id);
    }
  }
  if (!targets.size) {
    const servers = document.querySelectorAll('#servers .server');
    targets.add(servers.length === 1 ? servers[0].id : 'fleet-heading');
  }
  const entries = [...targets].slice(0, 3).map(id => [id, targetLabel($(id))]);
  const key = JSON.stringify(entries);
  if (key === shownInvestigation) return;
  shownInvestigation = key;
  const list = $('investigate-links');
  const focused = list.contains(document.activeElement) ? document.activeElement.hash : '';
  const rows = entries.map(([id, label]) => {
    const item = element('li');
    const link = element('a', 'investigate-link');
    const url = demo ? new URL('https://example.com/mesh-health/') : new URL(location.pathname, location.origin);
    url.hash = id;
    link.href = url.hash;
    try { link.append(qrImage(url.href)); } catch { /* Keep the clickable link if the URL is too long. */ }
    link.append(element('span', null, label));
    item.append(link);
    return item;
  });
  list.replaceChildren(...rows);
  $('investigate').hidden = !rows.length;
  if (focused) {
    const links = [...list.querySelectorAll('a')];
    (links.find(link => link.hash === focused) ?? links[0])?.focus({ preventScroll: true });
  }
}

let openedHash;
function revealHash() {
  const hash = location.hash ? location.hash.slice(1) : '';
  if (!hash) { openedHash = ''; return; }
  if (hash === openedHash) return;
  const target = $(hash);
  if (!target) return;
  openedHash = hash;
  if (target.matches('.app, .app-group-title')) {
    const group = target.closest('details');
    if (group) group.open = true;
  }
  target.scrollIntoView({ block: 'nearest' });
}

function metric(check) {
  const cell = element('div', 'metric');
  const state = stateOf(check.health);
  cell.dataset.state = state;
  const reading = element('dd', null, formatValue(check));
  if (check.warming_up) {
    cell.classList.add('metric-warming');
    reading.append(element('span', 'metric-note', 'Partial avg'));
  } else if (state !== 'ok') {
    reading.append(icon(states[state].icon), element('span', 'sr-only', states[state].label));
  }
  cell.append(element('dt', null, check.label), reading);
  return cell;
}

function createApp(server, check) {
  const row = element('li', 'app');
  row.id = appId(server, check);
  row.tabIndex = -1;
  const name = element('span', 'app-name');
  const timeline = element('div', 'timeline');
  const result = element('span', 'app-result');
  row.append(name, timeline, result);
  return { row, name, timeline, result };
}

function renderApp(view, check, range, now) {
  const state = stateOf(check.health);
  const showCode = (state === 'degraded' || state === 'down') && Number.isInteger(check.http_status)
    && (check.http_status < 200 || check.http_status >= 300);
  const measurement = showCode ? `HTTP ${check.http_status}` : Number.isFinite(check.value) ? formatValue(check) : '';
  const label = state === 'ok' ? 'Up' : states[state].label;
  const key = JSON.stringify([check.label, state, measurement, label]);
  if (key !== view.key) {
    view.key = key;
    view.name.textContent = check.label;
    view.result.replaceChildren();
    if (measurement) view.result.append(element('span', 'app-measurement', measurement));
    const status = element('span', 'app-state', label);
    status.dataset.state = state;
    view.result.append(status);
  }
  loadTimeline(view.timeline, check.application
    ? { ...check, label: `${check.application.name} · ${check.label}` }
    : check, range, now);
}

function historyRange(raw) {
  if (!raw || !/^\d+(h|d|w)$/.test(raw.window)) return null;
  const { first_bucket_at_ms: first, bucket_ms: step, bucket_count: count } = raw;
  if (!Number.isSafeInteger(first) || first < 0 || !Number.isSafeInteger(step) || step < 1
      || !Number.isInteger(count) || count < 1 || count > 64 || first + step * count > 8.64e15) return null;
  return { window: raw.window, first, step, count };
}

function loadTimeline(node, check, range, now) {
  const history = check.history;
  if (!range || typeof history !== 'string' || history.length !== range.count || /[^owx?.]/.test(history)) {
    if (selection?.node === node) dismissHistory();
    if (charts.has(node) || !node.firstChild) {
      charts.delete(node);
      node.replaceChildren(element('span', 'timeline-missing', 'History unavailable'));
      node.removeAttribute('tabindex');
      node.removeAttribute('role');
      node.removeAttribute('aria-label');
      node.removeAttribute('aria-describedby');
    }
    return;
  }

  let chart = charts.get(node);
  if (!chart) {
    const svg = svgNode('svg');
    svg.setAttribute('aria-hidden', 'true');
    svg.setAttribute('preserveAspectRatio', 'none');
    const paths = Object.fromEntries(Object.keys(buckets).filter(code => code !== '?').map(code => {
      const path = svgNode('path');
      path.dataset.bucket = code;
      svg.append(path);
      return [code, path];
    }));
    const marker = svgNode('rect');
    marker.setAttribute('class', 'timeline-marker');
    marker.setAttribute('width', '9.1');
    marker.setAttribute('height', '17');
    marker.setAttribute('y', '.5');
    marker.setAttribute('visibility', 'hidden');
    svg.append(marker);
    node.tabIndex = 0;
    node.setAttribute('role', 'group');
    node.setAttribute('aria-describedby', 'history-instructions');
    node.replaceChildren(svg);
    chart = { svg, paths, marker };
    charts.set(node, chart);
  }

  if (chart.history !== history) {
    const shapes = { o: [], w: [], x: [], '.': [] };
    [...history].forEach((code, i) => {
      for (const [y, height] of buckets[code].marks) {
        shapes[code === '?' ? '.' : code].push(`M${i * 10 + 1} ${y}h8v${height}h-8z`);
      }
    });
    chart.svg.setAttribute('viewBox', `0 0 ${history.length * 10} 18`);
    for (const [code, path] of Object.entries(chart.paths)) path.setAttribute('d', shapes[code].join(''));
  }
  const key = JSON.stringify([history, check.label, range.window]);
  if (chart.key !== key) {
    const counts = new Map();
    for (const code of history) counts.set(code, (counts.get(code) ?? 0) + 1);
    const summary = Object.entries(buckets).filter(([code]) => counts.has(code))
      .map(([code, bucket]) => `${counts.get(code)} ${bucket.label.toLowerCase()}`).join(', ');
    node.setAttribute('aria-label', `${check.label}, last ${range.window}: ${summary}.`);
    chart.key = key;
  }
  const previousRange = chart.range;
  const changed = chart.history !== history || previousRange?.first !== range.first || previousRange?.step !== range.step;
  Object.assign(chart, { history, range, now, label: check.label });
  if (changed && previousRange && selection?.node === node) {
    const selectedTime = previousRange.first + selection.index * previousRange.step;
    showHistory(node, Math.floor((selectedTime - range.first) / range.step), selection.announce);
  }
}

function dismissHistory() {
  if (!selection) return;
  charts.get(selection.node)?.marker.setAttribute('visibility', 'hidden');
  $('history-tooltip').hidden = true;
  selection = undefined;
}

function showHistory(node, index, announce = false) {
  const { history, range, now, label, marker, svg } = charts.get(node);
  const i = Math.min(history.length - 1, Math.max(0, index));
  if (selection?.node !== node) dismissHistory();
  selection = { node, index: i, announce };
  marker.setAttribute('x', String(i * 10 + .45));
  marker.setAttribute('visibility', 'visible');
  const start = range.first + range.step * i;
  const end = Math.max(start, Math.min(start + range.step, now));
  const times = intervalTime.formatRange(start, end) + (demo ? ' UTC' : '');
  const bucket = buckets[history[i]];
  const tooltip = $('history-tooltip');
  tooltip.dataset.state = bucket.state;
  $('history-result').textContent = bucket.label;
  $('history-time').textContent = times;
  tooltip.hidden = false;
  const bounds = svg.getBoundingClientRect();
  const target = node.getBoundingClientRect();
  const box = tooltip.getBoundingClientRect();
  const left = bounds.left + (i + .5) * bounds.width / history.length - box.width / 2;
  const above = target.top - box.height;
  tooltip.style.left = `${Math.max(8, Math.min(left, document.documentElement.clientWidth - box.width - 8))}px`;
  tooltip.style.top = `${above < 8 ? target.bottom : above}px`;
  if (announce) $('history-announcement').textContent = `${label}. ${times}. ${bucket.label}. Interval ${i + 1} of ${history.length}.`;
}

function bindHistory() {
  const container = $('servers');
  const chartFrom = event => event.target instanceof Element ? event.target.closest('.timeline') : null;
  const pointAt = event => {
    const node = chartFrom(event);
    const chart = charts.get(node);
    if (!chart) return;
    const bounds = chart.svg.getBoundingClientRect();
    if (!bounds.width) return;
    const index = Math.floor((event.clientX - bounds.left) * chart.history.length / bounds.width);
    if (node !== selection?.node || index !== selection.index) showHistory(node, index);
  };
  container.addEventListener('pointermove', event => { if (event.pointerType !== 'touch') pointAt(event); });
  const tooltip = $('history-tooltip');
  const leaveHistory = event => {
    const node = selection?.node;
    const next = event.relatedTarget;
    if (node && !node.contains(next) && !tooltip.contains(next) && document.activeElement !== node) dismissHistory();
  };
  container.addEventListener('pointerout', event => {
    if (chartFrom(event) === selection?.node) leaveHistory(event);
  });
  tooltip.addEventListener('pointerleave', leaveHistory);
  container.addEventListener('click', event => { if (event.detail) pointAt(event); });
  container.addEventListener('focusin', event => {
    const chart = charts.get(event.target);
    if (chart && event.target.matches(':focus-visible')) showHistory(event.target, chart.history.length - 1, true);
  });
  container.addEventListener('focusout', event => {
    if (event.target === selection?.node) dismissHistory();
  });
  container.addEventListener('keydown', event => {
    const chart = charts.get(event.target);
    if (!chart) return;
    const index = selection?.node === event.target ? selection.index : chart.history.length - 1;
    const next = { ArrowLeft: index - 1, ArrowRight: index + 1, Home: 0, End: chart.history.length - 1 }[event.key];
    if (next === undefined) return;
    event.preventDefault();
    showHistory(event.target, next, true);
  });
  document.addEventListener('keydown', event => { if (event.key === 'Escape') dismissHistory(); });
  document.addEventListener('pointerdown', event => {
    if (!chartFrom(event) && !tooltip.contains(event.target)) dismissHistory();
  });
  window.addEventListener('scroll', dismissHistory, { passive: true });
  window.addEventListener('resize', dismissHistory);
}

function age(now, timestamp) {
  if (!Number.isFinite(timestamp)) return '';
  const seconds = Math.floor(Math.max(0, now - timestamp) / 1000);
  if (seconds < 60) return `${seconds}s ago`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m ago`;
  if (seconds < 86_400) return `${Math.floor(seconds / 3600)}h ago`;
  return `${Math.floor(seconds / 86_400)}d ago`;
}

function reportLabel(server, now) {
  if (server.reporting === 'waiting') return 'Awaiting first report';
  if (server.reporting === 'stale') return `Last report ${age(now, server.last_report_at_ms)}`;
  return '';
}

function createCard(id) {
  const card = element('article', 'server');
  card.id = `server-${id}`;
  card.tabIndex = -1;
  const head = element('header', 'server-header');
  const identity = element('div', 'server-identity');
  const title = element('h3');
  title.id = `name-${id}`;
  card.setAttribute('aria-labelledby', title.id);
  const location = element('p');
  const status = element('div');
  identity.append(title, location);
  head.append(identity, status);
  const metrics = element('dl', 'metrics');
  metrics.setAttribute('aria-label', 'Server metrics');
  const groups = element('ul', 'app-groups');
  groups.setAttribute('aria-label', 'Application groups');
  const list = element('ul', 'apps');
  list.setAttribute('aria-label', 'Application checks');
  const empty = element('p', 'no-data');
  card.append(head, metrics, groups, list, empty);
  return { card, title, location, status, metrics, groups, list, empty, apps: new Map(), groupViews: new Map() };
}

function syncText(node, text) {
  if (node.textContent !== text) node.textContent = text;
}

function removeMissing(views, keep, key) {
  for (const [id, view] of views) {
    const node = view[key];
    if (!keep.has(id)) {
      if (selection && node.contains(selection.node)) dismissHistory();
      node.remove();
      views.delete(id);
    }
  }
}

function splitApplications(checks) {
  const groups = new Map();
  const standalone = [];
  for (const check of checks) {
    if (check.kind !== 'application') continue;
    if (!check.application) {
      standalone.push(check);
      continue;
    }
    const { id, name } = check.application;
    if (!groups.has(id)) groups.set(id, { name, checks: [] });
    groups.get(id).checks.push(check);
  }
  return { groups, standalone };
}

function createGroup(server, application) {
  const row = element('li', 'app-group');
  const details = element('details');
  const summary = element('summary', 'app-group-header');
  const title = element('span', 'app-group-title');
  title.id = groupHeadingId(server, application);
  const count = element('span', 'app-group-count');
  const status = element('span', 'app-group-status');
  status.append(dot(), element('span'));
  summary.append(icon('chevron', 'app-group-chevron'), title, count, status);
  const list = element('ul', 'apps app-group-checks');
  list.setAttribute('aria-labelledby', title.id);
  details.append(summary, list);
  details.addEventListener('toggle', () => {
    if (!details.open && selection && list.contains(selection.node)) dismissHistory();
  });
  row.append(details);
  return { row, details, title, count, status, list };
}

function renderAppRows(views, list, checks, server, range, now) {
  checks.forEach((check, index) => {
    let app = views.get(check.id);
    if (!app) views.set(check.id, app = createApp(server, check.id));
    renderApp(app, check, range, now);
    const next = list.children[index] ?? null;
    if (next !== app.row) list.insertBefore(app.row, next);
  });
}

function renderCard(view, server, range, now) {
  syncText(view.title, server.name);
  const location = [server.location, reportLabel(server, now)].filter(Boolean).join(' · ');
  syncText(view.location, location);
  view.location.hidden = !location;
  const label = server.reporting === 'stale' ? 'Not reporting' : server.reporting === 'waiting' ? 'Waiting' : states[stateOf(server.health)].label;
  const badgeKey = `${server.health}:${label}`;
  if (view.badgeKey !== badgeKey) {
    view.status.replaceChildren(badge(server.health, label));
    view.badgeKey = badgeKey;
  }
  const metrics = server.checks.filter(check => check.kind !== 'application');
  const key = JSON.stringify(metrics.map(({ id, label, kind, value, health, warming_up }) => [id, label, kind, value, health, warming_up]));
  if (view.metricsKey !== key) {
    view.metrics.replaceChildren(...metrics.map(metric));
    view.metrics.hidden = !metrics.length;
    view.metricsKey = key;
  }
  const { groups, standalone } = splitApplications(server.checks);
  view.groups.hidden = groups.size === 0;
  view.list.hidden = standalone.length === 0;
  view.empty.hidden = groups.size + standalone.length > 0;
  if (!view.empty.hidden) syncText(view.empty, server.checks.length ? 'No application checks configured.' : 'Waiting for checks from this server.');
  const keep = new Set(standalone.map(check => check.id));
  for (const { checks } of groups.values()) {
    for (const check of checks) keep.add(check.id);
  }
  removeMissing(view.apps, keep, 'row');

  let index = 0;
  for (const [id, { name, checks }] of groups) {
    let group = view.groupViews.get(id);
    if (!group) view.groupViews.set(id, group = createGroup(server.id, id));
    syncText(group.title, name);
    syncText(group.count, `${checks.length} ${checks.length === 1 ? 'check' : 'checks'}`);
    const health = checks.some(check => check.health === 'down') ? 'down'
      : checks.some(check => check.health === 'degraded') ? 'degraded'
      : checks.every(check => check.health === 'ok') ? 'ok' : 'unknown';
    group.status.dataset.state = health;
    const healthy = health === 'ok';
    syncText(group.status.lastElementChild, healthy ? 'Up' : states[health].label);
    // Keep manual toggles through polling, but reopen a group when a new problem appears.
    if (group.health !== health) {
      group.details.open = !healthy || group.list.contains(document.activeElement);
      group.health = health;
    }
    renderAppRows(view.apps, group.list, checks, server.id, range, now);
    const next = view.groups.children[index++] ?? null;
    if (next !== group.row) view.groups.insertBefore(group.row, next);
  }
  renderAppRows(view.apps, view.list, standalone, server.id, range, now);
  removeMissing(view.groupViews, groups, 'row');
}

function renderServers(servers, empty, now, range) {
  const container = $('servers');
  const focused = document.activeElement;
  const fallback = focused.closest('.server');
  removeMissing(cards, new Set(servers.map(server => server.id)), 'card');
  if (!servers.length) {
    if (!container.firstElementChild) container.append(element('p', 'fleet-empty'));
    syncText(container.firstElementChild, empty);
    if (fallback) $('fleet-heading').focus({ preventScroll: true });
    return;
  }
  container.querySelector('.fleet-empty')?.remove();
  servers.forEach((server, index) => {
    let card = cards.get(server.id);
    if (!card) cards.set(server.id, card = createCard(server.id));
    renderCard(card, server, range, now);
    const next = container.children[index] ?? null;
    if (next !== card.card) container.insertBefore(card.card, next);
  });
  if (fallback && document.activeElement !== focused) {
    const target = focused.isConnected ? focused : fallback.isConnected ? fallback : $('fleet-heading');
    target.focus({ preventScroll: true });
  }
}

function render(snapshot, connectionFailed = false) {
  const { servers = [], issues = [], generated_at_ms: now } = snapshot;
  const health = stateOf(snapshot.health);
  const state = states[health];
  const hasServers = servers.length > 0;
  const title = connectionFailed ? 'Vault unreachable' : !hasServers ? 'Awaiting collectors' : state.title;
  const text = connectionFailed ? 'Current server and application health cannot be confirmed.'
    : !hasServers ? 'No servers are enrolled in this vault yet.'
    : health === 'ok' && servers.some(s => s.checks.some(c => c.warming_up))
      ? 'No active issues. Some averages are still warming up.' : state.text;
  $('verdict').dataset.state = health;
  $('verdict-title').textContent = title;
  $('verdict-detail').textContent = text;
  if ($('state-symbol').dataset.icon !== state.icon) {
    $('state-symbol').replaceChildren(icon(state.icon));
    $('state-symbol').dataset.icon = state.icon;
  }
  const reporting = servers.filter(server => server.reporting === 'fresh').length;
  const coverage = $('coverage');
  coverage.hidden = !hasServers;
  if (hasServers) syncText(coverage, `${reporting} of ${servers.length} ${servers.length === 1 ? 'server' : 'servers'} reporting`);

  if (Number.isFinite(now)) {
    const time = $('refresh-time');
    const date = new Date(now);
    time.dateTime = date.toISOString();
    time.textContent = `${clock.format(date)}${demo ? ' UTC' : ''}`;
    time.title = date.toISOString();
    $('refresh-label').textContent = demo ? 'Sample data ·' : 'Updated';
    $('refresh').hidden = false;
  } else if (connectionFailed) {
    $('refresh-label').textContent = 'Last successful refresh';
  }
  const announcement = `${title}. ${issues.length} current ${issues.length === 1 ? 'issue' : 'issues'}.`;
  if ($('announcement').textContent !== announcement) $('announcement').textContent = announcement;

  const warming = servers.some(server => server.checks.some(check => check.warming_up));
  renderIssues(issues, health, warming ? 'Collecting readings for the rolling averages.' : 'There are no enrolled servers to check.');
  const appCount = servers.reduce((total, server) => {
    const { groups, standalone } = splitApplications(server.checks);
    return total + groups.size + standalone.length;
  }, 0);
  syncText($('fleet-count'), hasServers ? `${servers.length} monitored · ${appCount} ${appCount === 1 ? 'app' : 'apps'}` : '');
  const range = historyRange(snapshot.app_history);
  $('history-key').hidden = !range || !appCount;
  if (range) syncText($('history-window'), range.window);
  const empty = connectionFailed ? 'Server readings will return when the vault reconnects.'
    : 'Enroll a collector in the vault configuration to start receiving readings.';
  renderServers(servers, empty, now, range);
  investigationTargets = issues.flatMap(issue => {
    const server = servers.find(s => s.id === issue.server_id);
    if (!server) return [];
    const check = server.checks.find(c => c.id === issue.check_id);
    const id = issue.scope === 'application' && check
      ? (check.application ? groupHeadingId(server.id, check.application.id) : appId(server.id, check.id))
      : `server-${server.id}`;
    return $(id) ? [id] : [];
  });
  renderInvestigation();
  revealHash();
}

async function poll() {
  try {
    const response = await fetch(new URL('../api/v1/status', import.meta.url), {
      cache: 'no-store', credentials: 'same-origin', signal: AbortSignal.timeout(4500),
    });
    if (!response.ok) throw new Error('Status request failed');
    const snapshot = await response.json();
    if (!Array.isArray(snapshot.servers) || !Array.isArray(snapshot.issues)) throw new Error('Status response is incomplete');
    if (Number.isInteger(snapshot.refresh_every_seconds) && snapshot.refresh_every_seconds >= 1 && snapshot.refresh_every_seconds <= 300) {
      refreshSeconds = snapshot.refresh_every_seconds;
    }
    render(snapshot);
  } catch {
    render({ issues: [{ scope: 'reporting', health: 'unknown', title: 'Could not reach the health vault',
      detail: 'The dashboard will retry automatically. If it persists, check the vault service.' }] }, true);
  } finally {
    setTimeout(poll, refreshSeconds * 1000);
  }
}

$('state-symbol').append(icon('unknown'));
$('state-symbol').dataset.icon = 'unknown';
bindHistory();
window.addEventListener('hashchange', revealHash);
$('incident-more').addEventListener('click', event => setIncidentExpansion(event.currentTarget.getAttribute('aria-expanded') !== 'true'));
if (demo) {
  const data = JSON.parse($('preview-snapshot').textContent);
  render(data);
  renderIncidents(data.incident_history);
} else {
  poll().then(pollIncidents);
}
