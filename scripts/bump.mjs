// 一键升版：npm run bump -- <x.y.z>
// 同步更新 tauri.conf.json / package.json / Cargo.toml 三处版本号
// （Cargo.lock 由下次构建自动刷新）。tag 名必须与 tauri.conf.json 的
// version 一致，tauri-action 才能按 v__VERSION__ 找到 tag 并建 draft。
import { readFileSync, writeFileSync } from "node:fs";

const v = process.argv[2];
if (!v || !/^\d+\.\d+\.\d+$/.test(v)) {
  console.error("用法：npm run bump -- <x.y.z>   例如 npm run bump -- 0.1.1");
  process.exit(1);
}

const files = [
  ["src-tauri/tauri.conf.json", /("version":\s*")\d+\.\d+\.\d+(")/, `$1${v}$2`],
  ["package.json", /("version":\s*")\d+\.\d+\.\d+(")/, `$1${v}$2`],
  ["src-tauri/Cargo.toml", /^(version\s*=\s*")\d+\.\d+\.\d+(")/m, `$1${v}$2`],
];

for (const [file, re, rep] of files) {
  const s = readFileSync(file, "utf8");
  if (!re.test(s)) {
    console.error(`未在 ${file} 中匹配到版本号，请手工检查`);
    process.exit(1);
  }
  writeFileSync(file, s.replace(re, rep));
  console.log(`OK  ${file} -> ${v}`);
}

console.log(`
下一步：
  git commit -am "release: v${v}" && git push
  git tag v${v} && git push origin v${v}    # push tag 后 CI 自动打包进 draft release
`);
