const states = {
  ok: { title: 'All good', text: 'All monitored checks are within their configured limits.', label: 'Operational', icon: 'check' },
  degraded: { title: 'Needs attention', text: 'At least one check is outside its normal range.', label: 'Degraded', icon: 'warning' },
  down: { title: 'Critical issues', text: 'A check failed or crossed a critical limit.', label: 'Critical', icon: 'critical' },
  unknown: { title: 'Status unconfirmed', text: 'Some checks have not reported a current reading.', label: 'Unconfirmed', icon: 'unknown' },
};

const units = {
  cpu: '%', memory: '%', temperature: '°C', fan: ' RPM', disk_space: '%',
  disk_io: '%', download: ' Mbps', upload: ' Mbps', application: ' ms',
};
const scopeLabels = { server: 'Server issue', application: 'Application issue', reporting: 'Reporting issue' };
const icons = {
  check: 'M20 11v1a8 8 0 1 1-4.7-7.3M20 5l-8.7 8.7-3-3',
  warning: 'M10.3 4.7 3.1 17.4a1.6 1.6 0 0 0 1.4 2.4h15a1.6 1.6 0 0 0 1.4-2.4L13.7 4.7a2 2 0 0 0-3.4 0ZM12 9v4m0 3h.01',
  critical: 'M9 3h6l6 6v6l-6 6H9l-6-6V9l6-6Zm.5 6.5 5 5m0-5-5 5',
  unknown: 'M12 21a9 9 0 1 1 0-18 9 9 0 0 1 0 18Zm-2.4-11.3a2.45 2.45 0 1 1 3.8 2c-.9.55-1.4 1.1-1.4 1.9m0 3.25h.01',
  coverage: 'M5 6h14M5 12h14M5 18h14M2 6h.01M2 12h.01M2 18h.01',
  arrow: 'M4.5 12h14m-5-5 5 5-5 5',
  server: 'M5 4.5h14A1.5 1.5 0 0 1 20.5 6v3A1.5 1.5 0 0 1 19 10.5H5A1.5 1.5 0 0 1 3.5 9V6A1.5 1.5 0 0 1 5 4.5Zm0 9h14a1.5 1.5 0 0 1 1.5 1.5v3a1.5 1.5 0 0 1-1.5 1.5H5A1.5 1.5 0 0 1 3.5 18v-3A1.5 1.5 0 0 1 5 13.5Zm2.4-6h.01m-.01 9h.01m9.69-9h1m-1 9h1',
};

const $ = id => document.getElementById(id);
const demo = document.body.dataset.mode === 'demo';
const number = new Intl.NumberFormat('en', { maximumFractionDigits: 1 });
const clock = new Intl.DateTimeFormat('en-GB', {
  hour: '2-digit', minute: '2-digit', second: '2-digit', hourCycle: 'h23',
  ...(demo ? { timeZone: 'UTC' } : {}),
});
let refreshSeconds = 5;
let shownIssues;
let shownServers;

function element(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined && text !== null) node.textContent = text;
  return node;
}

function icon(name, className) {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  if (className) svg.setAttribute('class', className);
  const path = document.createElementNS(ns, 'path');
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

function badge(health, label, className = 'badge') {
  const state = stateOf(health);
  const node = element('span', className);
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
    row.href = `#server-${encodeURIComponent(issue.server_id)}`;
    row.dataset.issue = JSON.stringify([issue.server_id, issue.scope, issue.title]);
  }
  const state = stateOf(issue.health);
  row.dataset.state = state;
  const copy = element('div', 'issue-copy');
  copy.append(
    element('span', 'issue-scope', scopeLabels[issue.scope] ?? 'Status issue'),
    element('strong', 'issue-title', issue.title),
    element('p', 'issue-detail', issue.detail),
  );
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
    const list = element('ul', 'issue-list');
    list.append(...issues.map(issueRow));
    container.replaceChildren(list);
  } else if (health === 'ok') {
    const note = element('div', 'clear-note');
    const copy = element('div');
    copy.append(element('strong', null, 'No open issues'), element('p', null, 'Servers and applications are operating normally.'));
    note.append(icon('check'), copy);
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

function metric(check) {
  const cell = element('div', 'metric');
  const state = stateOf(check.health);
  cell.dataset.state = state;
  const reading = element('dd');
  reading.append(element('strong', null, formatValue(check)));
  if (state !== 'ok') {
    const label = state === 'degraded' ? 'Warning' : state === 'unknown' ? 'Unavailable' : 'Critical';
    reading.append(element('small', null, label));
  }
  cell.append(element('dt', null, check.label), reading);
  return cell;
}

function application(check) {
  const row = element('li', 'app');
  const result = element('span', 'app-result');
  const state = stateOf(check.health);
  const httpFailure = Number.isInteger(check.http_status) && (check.http_status < 200 || check.http_status >= 300);
  const down = state === 'down' && (httpFailure || check.http_status == null);
  if (httpFailure && (state === 'down' || state === 'degraded')) {
    result.append(element('span', 'app-measurement', `HTTP ${check.http_status}`));
  } else if (Number.isFinite(check.value)) {
    result.append(element('span', 'app-measurement', formatValue(check)));
  }
  result.append(badge(state, down ? 'Down' : undefined, 'app-state'));
  row.append(element('span', 'app-name', check.label), result);
  return row;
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

function serverCard(server, now) {
  const card = element('article', 'server');
  card.id = `server-${server.id}`;
  card.tabIndex = -1;
  const head = element('header', 'server-header');
  const identity = element('div');
  const title = element('h3', null, server.name);
  title.id = `name-${server.id}`;
  card.setAttribute('aria-labelledby', title.id);
  identity.append(title);
  const location = [server.location, reportLabel(server, now)].filter(Boolean).join(' · ');
  if (location) identity.append(element('p', null, location));
  const label = server.reporting === 'stale' ? 'Not reporting' : server.reporting === 'waiting' ? 'Waiting' : undefined;
  head.append(icon('server', 'server-icon'), identity, badge(server.health, label));
  card.append(head);
  if (!server.checks.length) {
    card.append(element('p', 'no-data', 'Checks will appear when this server first reports.'));
    return card;
  }
  const metrics = server.checks.filter(check => check.kind !== 'application');
  const apps = server.checks.filter(check => check.kind === 'application');
  if (metrics.length) {
    const grid = element('dl', 'metrics');
    grid.setAttribute('aria-label', 'Server metrics');
    grid.append(...metrics.map(metric));
    card.append(grid);
  }
  const appSection = element('div', 'apps');
  appSection.append(element('h4', null, 'Applications'));
  if (apps.length) {
    const list = element('ul');
    list.append(...apps.map(application));
    appSection.append(list);
  } else {
    appSection.append(element('p', 'no-data', 'No application checks configured.'));
  }
  card.append(appSection);
  return card;
}

function renderServers(servers, empty, now) {
  const key = JSON.stringify([servers, empty, servers.map(server => reportLabel(server, now))]);
  if (key === shownServers) return;
  shownServers = key;
  const container = $('servers');
  const focusedServer = container.contains(document.activeElement) ? document.activeElement.closest('.server')?.id : null;
  if (servers.length) container.replaceChildren(...servers.map(server => serverCard(server, now)));
  else container.replaceChildren(element('p', 'fleet-empty', empty));
  if (focusedServer) $(focusedServer)?.focus({ preventScroll: true });
}

function render(snapshot, connectionFailed = false) {
  const { servers = [], issues = [], generated_at_ms: now } = snapshot;
  const health = stateOf(snapshot.health);
  const state = states[health];
  const hasServers = servers.length > 0;
  const title = connectionFailed ? 'Vault unreachable' : !hasServers ? 'Awaiting collectors' : state.title;
  const text = connectionFailed ? 'Current server and application health cannot be confirmed.'
    : !hasServers ? 'No servers are enrolled in this vault yet.' : state.text;
  const feed = $('feed');
  feed.dataset.state = demo || connectionFailed ? 'unknown' : 'ok';
  $('feed-text').textContent = demo ? 'Sample data' : connectionFailed ? 'Feed unavailable' : 'Live feed';
  if (demo) feed.dataset.demo = '';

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
  if (hasServers) coverage.replaceChildren(icon('coverage'), `${reporting} of ${servers.length} ${servers.length === 1 ? 'server' : 'servers'} reporting`);

  if (Number.isFinite(now)) {
    const time = $('refresh-time');
    const date = new Date(now);
    time.dateTime = date.toISOString();
    time.textContent = `${clock.format(date)}${demo ? ' UTC' : ''}`;
    time.title = date.toISOString();
    $('refresh-label').textContent = demo ? 'Sample snapshot' : 'Last refreshed';
    $('refresh').hidden = false;
  } else if (connectionFailed) {
    $('refresh-label').textContent = 'Last successful refresh';
  }
  const announcement = `${title}. ${issues.length} current ${issues.length === 1 ? 'issue' : 'issues'}.`;
  if ($('announcement').textContent !== announcement) $('announcement').textContent = announcement;

  renderIssues(issues, health, 'There are no enrolled servers to check.');
  const appCount = servers.reduce((total, server) => total + server.checks.filter(check => check.kind === 'application').length, 0);
  $('fleet-count').textContent = hasServers ? `${servers.length} ${servers.length === 1 ? 'server' : 'servers'} · ${appCount} app ${appCount === 1 ? 'check' : 'checks'}` : '';
  const empty = connectionFailed ? 'Server readings will return when the vault connection recovers.'
    : 'Enroll a collector in the vault configuration to start receiving readings.';
  renderServers(servers, empty, now);
  $('footer-note').textContent = demo ? 'Illustrative snapshot · Not a live feed' : `Refreshes every ${refreshSeconds} ${refreshSeconds === 1 ? 'second' : 'seconds'}.`;
}

async function poll() {
  try {
    const response = await fetch('/api/v1/status', {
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
if (demo) {
  render(JSON.parse($('preview-snapshot').textContent));
} else {
  poll();
}
