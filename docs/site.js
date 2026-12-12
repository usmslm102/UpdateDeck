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

const api = 'https://api.github.com/repos/usmslm102/UpdateDeck/actions/';
async function github(path) {
  const response = await fetch(api + path, {credentials:'omit', referrerPolicy:'no-referrer', signal:AbortSignal.timeout(8000)});
  if (!response.ok) throw new Error('Status unavailable');
  return response.json();
}
async function builds() {
  const [run] = (await github('workflows/ci.yml/runs?branch=main&event=push&per_page=1')).workflow_runs;
  if (!run || !Number.isSafeInteger(run.id)) return;
  const {jobs} = await github('runs/' + run.id + '/jobs');
  const url = 'https://github.com/usmslm102/UpdateDeck/actions/runs/' + run.id;
  for (const link of document.querySelectorAll('[data-job]')) {
    const job = jobs.find(j => j.name.startsWith(link.dataset.job));
    if (!job) continue;
    const state = job.conclusion || job.status;
    const label = {success:'Passed', failure:'Failed', in_progress:'Building', queued:'Queued', cancelled:'Cancelled', timed_out:'Timed out'}[state] || 'View build';
    link.querySelector('span').textContent = label + ' ↗';
    link.dataset.ok = String(state === 'success');
    link.href = url;
  }
  document.querySelector('#status').textContent = 'Latest main build · ' + run.head_sha.slice(0,7) + ' · ' + new Date(run.created_at).toLocaleDateString() + '. A passing build doesn’t verify a live scan.';
}
builds().catch(() => { /* Keep the static workflow links when GitHub is unreachable. */ });
