//! 仅供小型、已停止后台同步的试验场。工作树指针、远端地址与现状单包含绝对路径，
//! 因此各分支串行回到原路径，每次从同一份只读内容重建全部可写文件。

use super::{Cluster, Machine, WAIT_LIMIT, residual_cluster_processes};
use aigit_plugin_kit::testing::wait_centers_idle;
use std::fs::{self, File, Metadata};
use std::io::Write;
use std::path::{Path, PathBuf};

impl Cluster {
    /// 保留现场时每个场景仍单独建仓，方便检查全部工作目录和远端。
    pub fn replay_cases<T, S>(
        tag: &str,
        names: &[&str],
        cases: impl IntoIterator<Item = T>,
        prepare: impl Fn(&Self) -> S,
        mut run: impl FnMut(&Self, &S, T),
    ) {
        if std::env::var_os("AIGIT_TEST_KEEP").is_some() {
            for case in cases {
                let cluster = Self::new(tag, names);
                run(&cluster, &prepare(&cluster), case);
            }
        } else {
            let cluster = Self::new(tag, names);
            let start = prepare(&cluster);
            cluster.replay_from_here(cases, |case| run(&cluster, &start, case));
        }
    }

    /// 准备步骤只跑一遍。各次执行都使用真实仓库和新进程，不跨场景复用写过的状态。
    /// 仅适用于不更换程序、不依赖文件身份或时钟的手动同步场景。
    pub fn replay_from_here<T>(&self, cases: impl IntoIterator<Item = T>, mut run: impl FnMut(T)) {
        let centers: Vec<_> = self.machines.iter().map(Machine::data_dir).collect();
        let locks = self.all_multi_locks();
        let paths = self.all_roots();
        let assert_idle = || {
            assert!(
                wait_centers_idle(&centers, &locks, WAIT_LIMIT),
                "中心仍在写入"
            );
            let residual = residual_cluster_processes(&paths, &locks);
            assert!(residual.is_empty(), "重放前仍有后台进程或锁：{residual:?}");
        };

        assert_idle();
        let mut roots = vec![SavedRoot::capture(&self.root, &[])];
        for machine in &self.machines {
            let repo = &machine.inner;
            // 程序链接和夹具持有的运行锁跨轮保留。
            roots.push(SavedRoot::capture(
                &repo.root,
                &[&repo.bin_dir, repo.run_lock_path()],
            ));
        }
        for (index, case) in cases.into_iter().enumerate() {
            if index != 0 {
                assert_idle();
                for root in &roots {
                    root.restore();
                }
            }
            run(case);
        }
    }
}

struct SavedRoot<'a> {
    root: &'a Path,
    preserved: Vec<&'a Path>,
    directories: Vec<PathBuf>,
    files: Vec<(PathBuf, Metadata, Vec<u8>)>,
}

impl<'a> SavedRoot<'a> {
    fn capture(root: &'a Path, preserved: &[&'a Path]) -> Self {
        let mut saved = Self {
            root,
            preserved: preserved.to_vec(),
            directories: Vec::new(),
            files: Vec::new(),
        };
        saved.read_tree(root);
        saved
    }

    fn read_tree(&mut self, dir: &Path) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if self.preserved.contains(&path.as_path()) {
                continue;
            }
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                self.directories.push(path.clone());
                self.read_tree(&path);
            } else {
                assert!(meta.is_file(), "只重放普通文件和目录：{}", path.display());
                let bytes = fs::read(&path).unwrap();
                self.files.push((path, meta, bytes));
            }
        }
    }

    fn restore(&self) {
        // 先清掉上一轮所有内容，包括新增的引用、日志和工作目录。
        for entry in fs::read_dir(self.root).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if self.preserved.contains(&path.as_path()) {
                continue;
            }
            if entry.file_type().unwrap().is_dir() {
                fs::remove_dir_all(path).unwrap();
            } else {
                fs::remove_file(path).unwrap();
            }
        }
        for path in &self.directories {
            fs::create_dir(path).unwrap();
        }
        for (path, meta, bytes) in &self.files {
            let mut file = File::create_new(path).unwrap();
            file.write_all(bytes).unwrap();
            file.set_modified(meta.modified().unwrap()).unwrap();
            file.set_permissions(meta.permissions()).unwrap();
        }
    }
}
