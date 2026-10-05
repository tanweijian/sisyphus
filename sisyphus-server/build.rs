//! Server 构建前编译 Web，供 rust-embed 使用（debug 读盘、release 编译期嵌入）。
//! CI / Docker 已注入独立构建的 dist 时，以 SISYPHUS_SKIP_WEB_BUILD=1 跳过 npm。

use std::{
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    process::Command,
};

fn main() {
    let web = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("../sisyphus-web");
    let dist = web.join("dist");

    println!("cargo:rerun-if-env-changed=SISYPHUS_SKIP_WEB_BUILD");
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("SISYPHUS_SKIP_WEB_BUILD").as_deref() != Ok("1") {
        let mut inputs = watch_web_inputs(&web);
        inputs.push(PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("build.rs"));
        let fingerprint_file =
            PathBuf::from(env::var("OUT_DIR").unwrap()).join("web-build.fingerprint");
        let fingerprint = web_fingerprint(&inputs, &dist);
        // dist 由 npm 生成，Cargo 可能因产物时间戳再调用一次脚本。
        // 只有输入或产物变化、或入口页缺失时才重新执行 npm。
        if !dist.join("index.html").is_file()
            || fs::read_to_string(&fingerprint_file).ok().as_deref() != Some(&fingerprint)
        {
            build_web(&web);
            fs::write(&fingerprint_file, web_fingerprint(&inputs, &dist))
                .expect("保存前端构建状态失败");
        }
    }

    if !dist.is_dir() {
        fs::create_dir_all(&dist).expect("创建 sisyphus-web/dist 失败");
    }

    // dist 内容变化 → 本脚本重跑 → server 重编译：release 下 rust-embed 在编译期
    // 嵌入（ADR-0005），cargo 不感知 dist 内容，不声明则改完前端重编 server 仍嵌
    // 旧产物。声明后取代「包内任意文件变化即重跑」的默认规则。
    println!("cargo:rerun-if-changed={}", dist.display());

    // release 空嵌入守卫：debug 构建运行时读盘、前端可后补；release 是编译期嵌入，
    // 空 dist 意味着发布了一个没有前端的 server，静默失败不可接受。
    if env::var("PROFILE").as_deref() == Ok("release") && !dist.join("index.html").is_file() {
        println!(
            "cargo:warning=sisyphus-web/dist 无 index.html：release 构建将不内嵌前端，先在 sisyphus-web 执行 npm run build"
        );
    }
}

fn watch_web_inputs(web: &Path) -> Vec<PathBuf> {
    // 不监听整个工程目录：node_modules、dist 与 tsbuildinfo 都是构建输出。
    let mut inputs: Vec<_> = [
        "src",
        "public",
        "scripts",
        "package.json",
        "package-lock.json",
        "index.html",
        "vite.config.ts",
        "tsconfig.json",
        "tsconfig.app.json",
        "tsconfig.node.json",
    ]
    .into_iter()
    .map(|input| web.join(input))
    .collect();
    // Vite 的环境配置也影响构建；只监听已存在的文件，避免缺失路径导致每次重跑。
    for entry in fs::read_dir(web).expect("读取 sisyphus-web 目录失败") {
        let entry = entry.expect("读取 sisyphus-web 目录项失败");
        if entry.file_name().to_string_lossy().starts_with(".env") && entry.path().is_file() {
            inputs.push(entry.path());
        }
    }
    // npm ci / npm install 更新依赖后也应重新构建，不监听增量类型检查缓存。
    let installed_lock = web.join("node_modules/.package-lock.json");
    if installed_lock.is_file() {
        inputs.push(installed_lock);
    }
    inputs.sort();
    for input in &inputs {
        println!("cargo:rerun-if-changed={}", input.display());
    }
    inputs
}

fn web_fingerprint(inputs: &[PathBuf], dist: &Path) -> String {
    let mut hasher = DefaultHasher::new();
    for input in inputs {
        hash_path(input, &mut hasher);
    }
    hash_path(dist, &mut hasher);
    format!("{:016x}", hasher.finish())
}

fn hash_path(path: &Path, hasher: &mut DefaultHasher) {
    path.hash(hasher);
    if !path.exists() {
        false.hash(hasher);
        return;
    }
    let metadata = fs::metadata(path).expect("读取前端文件信息失败");
    metadata.len().hash(hasher);
    metadata
        .modified()
        .expect("读取前端修改时间失败")
        .hash(hasher);
    if metadata.is_dir() {
        let mut children: Vec<_> = fs::read_dir(path)
            .expect("读取前端目录失败")
            .map(|entry| entry.expect("读取前端目录项失败").path())
            .collect();
        children.sort();
        for child in children {
            hash_path(&child, hasher);
        }
    }
}

fn build_web(web: &Path) {
    assert!(
        web.join("node_modules").is_dir(),
        "缺少前端依赖：请先在 sisyphus-web 执行 npm ci（需要 Node.js >= 24）；\
         使用预构建 dist 或独立 Vite 开发服务时可设置 SISYPHUS_SKIP_WEB_BUILD=1"
    );

    // Windows 的 npm 是 npm.cmd，需要通过 cmd 执行；不能直接启动批处理文件。
    let mut command = if cfg!(windows) {
        let mut command = Command::new("cmd");
        command.args(["/D", "/C", "npm"]);
        command
    } else {
        Command::new("npm")
    };
    let status = command
        .args(["run", "build"])
        .current_dir(web)
        .status()
        .expect("无法执行 npm run build：请安装 Node.js >= 24 和 npm，并确保它们在 PATH 中");
    assert!(status.success(), "sisyphus-web 构建失败（{status}）");
    assert!(
        web.join("dist/index.html").is_file(),
        "sisyphus-web 构建未生成 dist/index.html"
    );
}
