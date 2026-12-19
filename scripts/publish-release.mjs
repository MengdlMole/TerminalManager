// Called only after all native builds succeed. Never publishes or modifies a public release.
import { createHash } from 'node:crypto';
import { readFile, readdir, writeFile, appendFile } from 'node:fs/promises';
import path from 'node:path';

const targets = ['x86_64-pc-windows-msvc', 'aarch64-apple-darwin', 'x86_64-apple-darwin', 'x86_64-unknown-linux-gnu'];
const directory = path.resolve('release-assets');
const { RELEASE_TAG: tag, RELEASE_VERSION: version, RELEASE_COMMIT: commit, GITHUB_TOKEN: token, GITHUB_REPOSITORY: repository } = process.env;
if (!token || !repository || !/^v\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/.test(tag ?? '') || tag !== `v${version}` || !/^[0-9a-f]{40}$/.test(commit ?? '')) {
  throw new Error('Missing or invalid release environment');
}
const assets = [];
const prerelease = version.includes('-');
for (const target of targets) {
  const manifest = JSON.parse(await readFile(path.join(directory, `manifest-${target}.json`), 'utf8'));
  if (manifest.target !== target || manifest.version !== version || manifest.commit !== commit) throw new Error(`Mismatched build: ${target}`);
  for (const asset of manifest.assets) {
    if (asset.name !== path.basename(asset.name) || !asset.name.includes(`_${version}_${target}`) || assets.includes(asset.name)) throw new Error('Invalid or duplicate asset name');
    const bytes = await readFile(path.join(directory, asset.name));
    if (createHash('sha256').update(bytes).digest('hex') !== asset.sha256) throw new Error(`Checksum mismatch: ${asset.name}`);
    assets.push(asset.name);
  }
}
// Reject unexpected files, rather than accidentally publishing a local build or credentials.
const expected = new Set([...assets, ...targets.map(target => `manifest-${target}.json`)]);
for (const name of await readdir(directory)) {
  if (!expected.has(name) && name !== 'SHA256SUMS.txt') throw new Error(`Unexpected release file: ${name}`);
}
const checksums = [];
for (const name of assets.toSorted()) {
  checksums.push(`${createHash('sha256').update(await readFile(path.join(directory, name))).digest('hex')}  ${name}`);
}
await writeFile(path.join(directory, 'SHA256SUMS.txt'), checksums.join('\n') + '\n');
assets.push('SHA256SUMS.txt');

const api = process.env.GITHUB_API_URL || 'https://api.github.com';
const base = `${api}/repos/${repository}`;
const headers = { Authorization: `Bearer ${token}`, Accept: 'application/vnd.github+json', 'X-GitHub-Api-Version': '2022-11-28' };
async function request(url, options = {}) {
  const response = await fetch(url, { ...options, headers: { ...headers, ...options.headers }, signal: AbortSignal.timeout(300000) });
  if (!response.ok) throw new Error(`GitHub API ${response.status}: ${await response.text()}`);
  return response.status === 204 ? null : response.json();
}
let release;
const existing = await fetch(`${base}/releases/tags/${encodeURIComponent(tag)}`, { headers, signal: AbortSignal.timeout(30000) });
if (existing.ok) {
  release = await existing.json();
} else if (existing.status === 404) {
  // The tag endpoint can omit unpublished drafts. Avoid creating a second one on retry.
  const candidates = await request(`${base}/releases?per_page=100`);
  release = candidates.find(item => item.tag_name === tag);
} else {
  throw new Error(`Cannot look up release: HTTP ${existing.status}`);
}
if (release) {
  if (!release.draft) throw new Error('Release already published; refusing to replace public assets. Use a new version tag.');
  if (release.prerelease !== prerelease) {
    release = await request(`${base}/releases/${release.id}`, {
      method: 'PATCH', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ prerelease }),
    });
  }
} else {
  release = await request(`${base}/releases`, {
    method: 'POST', headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ tag_name: tag, target_commitish: commit, name: `Terminal Manager ${tag}`, draft: true,
      prerelease, make_latest: 'false', body: `## Terminal Manager ${tag}

- 全新 Rust 原生桌面端，多个本地终端独立运行，切换时后台任务持续执行。
- 新增置顶、状态筛选、归档与恢复，支持快速切换、搜索终端及查找输出。
- 改进窗口缩放、中文和 Emoji 换行处理，优化后台输出及多终端并发控制。

### 升级说明
首次启动时可从经典版导入终端配置，之后使用独立工作空间。请使用本版本配套的 tmctl。重启应用后手动启动 Shell，归档前请先保存正在执行的任务。

### 下载
- Windows x64 使用 setup.exe，未进行发布者签名。
- macOS 请按芯片选择 Apple Silicon 或 Intel DMG。应用使用本地签名，未经 Apple 公证。
- Linux x64 提供 AppImage 和 DEB。
- 各平台的 tmctl 单独打包，下载后可对照 SHA256SUMS.txt 校验。

构建提交 ${commit}` }),
  });
}
const oldAssets = await request(`${base}/releases/${release.id}/assets?per_page=100`);
for (const name of assets) {
  // Reruns can replace only matching generated assets of an unpublished draft.
  const current = await request(`${base}/releases/${release.id}`);
  if (!current.draft) throw new Error('Release was published while uploading; aborting');
  const old = oldAssets.find(asset => asset.name === name);
  if (old) await request(`${base}/releases/assets/${old.id}`, { method: 'DELETE' });
  await request(`${release.upload_url.replace(/\{.*$/, '')}?name=${encodeURIComponent(name)}`, {
    method: 'POST', headers: { 'Content-Type': 'application/octet-stream' }, body: await readFile(path.join(directory, name)),
  });
  console.log(`Uploaded ${name}`);
}
console.log(`Draft ready: ${release.html_url}`);
if (process.env.GITHUB_STEP_SUMMARY) await appendFile(process.env.GITHUB_STEP_SUMMARY, `## Release draft\n\n[Review ${tag}](${release.html_url})\n\nAll four targets uploaded. The release remains a draft ${prerelease ? 'prerelease' : 'release'}; publish it manually after validation.\n`);
