const views = [
  ['01-overview', 'Security updates have their own tab. Anything UpdateDeck couldn’t verify stays separate from apps that are up to date.'],
  ['02-details', 'Select an app to compare versions, see where the result came from and find the next step.'],
  ['04-developer', 'Switch to Developer to see command-line tools and global packages separately from desktop apps.'],
  ['07-settings', 'Choose which sources can go online. Lookups for Python tools and Bun packages are off by default.']
];
const buttons = document.querySelectorAll('#views button');
const screenImage = document.querySelector('#screen');
buttons.forEach((button, i) => button.addEventListener('click', () => {
  const [file, caption] = views[i];
  buttons.forEach(item => item.setAttribute('aria-pressed', String(item === button)));
  document.querySelector('#caption').textContent = caption;
  screenImage.alt = 'UpdateDeck — ' + button.textContent + ' with sample data';
  screenImage.src = document.querySelector('#zoom').href = 'screenshots/' + file + '.png';
}));
document.querySelector('#views').hidden = false;

const repo = 'https://github.com/usmslm102/UpdateDeck';
async function github(path) {
  const response = await fetch('https://api.github.com/repos/usmslm102/UpdateDeck/' + path, {credentials:'omit', referrerPolicy:'no-referrer', signal:AbortSignal.timeout(8000)});
  if (!response.ok) throw new Error('GitHub unavailable');
  return response.json();
}

// The download links in the page point at a known release, so they work without
// JavaScript or when GitHub's API is unreachable. Here they move to the latest one.
async function latestRelease() {
  const release = await github('releases/latest');
  const tag = String(release.tag_name || '');
  if (!/^v\d+\.\d+\.\d+$/.test(tag) || !Array.isArray(release.assets)) return;
  const prefix = repo + '/releases/download/' + tag + '/';
  for (const link of document.querySelectorAll('[data-asset]')) {
    const asset = release.assets.find(a => typeof a.name === 'string' && a.name.endsWith(link.dataset.asset));
    if (asset && typeof asset.browser_download_url === 'string' && asset.browser_download_url === prefix + encodeURIComponent(asset.name)) {
      link.href = asset.browser_download_url;
    }
  }
  for (const label of document.querySelectorAll('[data-version]')) label.textContent = tag;
  document.querySelector('#notes').href = repo + '/releases/tag/' + tag;
}

// Point the hero button straight at this visitor's download.
function suggestDownload() {
  const ua = (navigator.userAgentData && navigator.userAgentData.platform) || navigator.platform || navigator.userAgent;
  const os = /mac/i.test(ua) && !/iphone|ipad/i.test(navigator.userAgent) ? 'mac'
    : /win/i.test(ua) ? 'windows'
    : /linux|x11/i.test(ua) && !/android/i.test(navigator.userAgent) ? 'linux' : null;
  const row = os && document.querySelector('[data-os="' + os + '"]');
  if (!row) return;
  row.classList.add('mine');
  const get = document.querySelector('#get');
  get.firstChild.textContent = 'Download for ' + row.querySelector('strong').textContent + ' ';
  get.href = row.querySelector('.get').href;
}

async function builds() {
  const [run] = (await github('actions/workflows/ci.yml/runs?branch=main&event=push&per_page=1')).workflow_runs;
  if (!run || !Number.isSafeInteger(run.id) || !/^[0-9a-f]{40}$/.test(run.head_sha)) return;
  const state = {success:'passed', failure:'failed', in_progress:'building', queued:'queued', cancelled:'cancelled', timed_out:'timed out'}[run.conclusion || run.status] || 'unknown';
  const status = document.querySelector('#status');
  const link = status.querySelector('a');
  link.href = repo + '/actions/runs/' + run.id;
  link.textContent = run.head_sha.slice(0, 7) + ' ↗';
  status.firstChild.textContent = 'Latest main build ' + state + ' · ' + new Date(run.created_at).toLocaleDateString() + ' · ';
}

suggestDownload();
latestRelease().then(suggestDownload).catch(() => { /* Keep the links in the page. */ });
builds().catch(() => { /* Keep the static Actions link. */ });
