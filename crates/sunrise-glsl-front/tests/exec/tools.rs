use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug)]
pub struct ExternalTools {
    pub glslang: PathBuf,
    pub spirv_val: PathBuf,
    pub spirv_dis: PathBuf,
    pub spirv_opt: Option<PathBuf>,
    tmp_dir: PathBuf,
}

impl ExternalTools {
    pub fn discover(glslang: PathBuf) -> Self {
        assert!(
            glslang.is_file(),
            "SUNRISE_GLSLANG does not point to an executable file: {}",
            glslang.display()
        );
        let spirv_val =
            find_tool("spirv-val").expect("spirv-val not found in PATH; install spirv-tools");
        let spirv_dis =
            find_tool("spirv-dis").expect("spirv-dis not found in PATH; install spirv-tools");
        let spirv_opt = find_tool("spirv-opt");
        let tmp_dir =
            std::env::temp_dir().join(format!("sunrise-glsl-exec-{}", std::process::id()));
        std::fs::create_dir_all(&tmp_dir).expect("failed to create temp dir for spirv tools");
        Self {
            glslang,
            spirv_val,
            spirv_dis,
            spirv_opt,
            tmp_dir,
        }
    }

    fn fresh_path(&self, stem: &str, ext: &str) -> PathBuf {
        let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        self.tmp_dir.join(format!("{stem}_{id}.{ext}"))
    }

    pub fn compile_glslang(&self, name: &str, source: &str) -> Result<Vec<u32>, String> {
        self.compile_glslang_stage(
            name,
            sunrise_glsl_front::stage::StageKind::Compute,
            source,
            &[],
        )
    }

    pub fn compile_glslang_stage(
        &self,
        name: &str,
        stage: sunrise_glsl_front::stage::StageKind,
        source: &str,
        extra_defines: &[&str],
    ) -> Result<Vec<u32>, String> {
        let (stage_flag, ext) = match stage {
            sunrise_glsl_front::stage::StageKind::Compute => ("comp", "comp"),
            sunrise_glsl_front::stage::StageKind::Vertex => ("vert", "vert"),
            sunrise_glsl_front::stage::StageKind::Fragment => ("frag", "frag"),
            other => return Err(format!("unsupported glslang exec stage {other:?}")),
        };
        let src_path = self.fresh_path(name, ext);
        let spv_path = self.fresh_path(name, "spv");
        std::fs::write(&src_path, source).map_err(|e| format!("write glsl failed: {e}"))?;
        let mut cmd = Command::new(&self.glslang);
        cmd.args(["-V", "--target-env", "vulkan1.3", "-S", stage_flag]);
        for def in extra_defines {
            cmd.args(["--define-macro", def]);
        }
        let out = cmd
            .arg("-o")
            .arg(&spv_path)
            .arg(&src_path)
            .output()
            .map_err(|e| format!("spawn glslang failed: {e}"))?;
        let _ = std::fs::remove_file(&src_path);
        if !out.status.success() {
            let _ = std::fs::remove_file(&spv_path);
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "glslang failed ({}):\n{}\n{}",
                out.status, stdout, stderr
            ));
        }
        let bytes = std::fs::read(&spv_path).map_err(|e| format!("read spv failed: {e}"))?;
        let _ = std::fs::remove_file(&spv_path);
        bytes_to_words(&bytes)
    }

    pub fn validate_spirv(&self, name: &str, words: &[u32]) -> Result<(), String> {
        let spv_path = self.fresh_path(name, "spv");
        std::fs::write(&spv_path, words_to_bytes(words))
            .map_err(|e| format!("write spv failed: {e}"))?;
        let out = Command::new(&self.spirv_val)
            .args(["--target-env", "vulkan1.3"])
            .arg(&spv_path)
            .output()
            .map_err(|e| format!("spawn spirv-val failed: {e}"))?;
        let _ = std::fs::remove_file(&spv_path);
        if !out.status.success() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "spirv-val failed ({}):\n{}\n{}",
                out.status, stdout, stderr
            ));
        }
        Ok(())
    }

    pub fn optimize_spirv(&self, name: &str, words: &[u32]) -> Result<Option<Vec<u32>>, String> {
        let Some(ref opt) = self.spirv_opt else {
            return Ok(None);
        };
        let in_path = self.fresh_path(name, "in.spv");
        let out_path = self.fresh_path(name, "opt.spv");
        std::fs::write(&in_path, words_to_bytes(words))
            .map_err(|e| format!("write spv failed: {e}"))?;
        let out = Command::new(opt)
            .args(["-O", "--target-env=vulkan1.3"])
            .arg(&in_path)
            .arg("-o")
            .arg(&out_path)
            .output()
            .map_err(|e| format!("spawn spirv-opt failed: {e}"))?;
        let _ = std::fs::remove_file(&in_path);
        if !out.status.success() {
            let _ = std::fs::remove_file(&out_path);
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!("spirv-opt failed ({}):\n{stderr}", out.status));
        }
        let bytes = std::fs::read(&out_path).map_err(|e| format!("read opt spv failed: {e}"))?;
        let _ = std::fs::remove_file(&out_path);
        bytes_to_words(&bytes).map(Some)
    }

    pub fn disassemble_spirv(&self, name: &str, words: &[u32]) -> String {
        let spv_path = self.fresh_path(name, "dis.spv");
        if std::fs::write(&spv_path, words_to_bytes(words)).is_err() {
            return "<failed to write spv for disassembly>".to_owned();
        }
        let out = Command::new(&self.spirv_dis)
            .args(["--no-color"])
            .arg(&spv_path)
            .output();
        let _ = std::fs::remove_file(&spv_path);
        match out {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
            Ok(o) => format!("<spirv-dis failed: {}>", String::from_utf8_lossy(&o.stderr)),
            Err(e) => format!("<spawn spirv-dis failed: {e}>"),
        }
    }
}

impl Drop for ExternalTools {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.tmp_dir);
    }
}

fn find_tool(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let fallback = Path::new("/usr/bin").join(name);
    fallback.is_file().then_some(fallback)
}

fn words_to_bytes(words: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(words.len() * 4);
    for &w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
    out
}

fn bytes_to_words(bytes: &[u8]) -> Result<Vec<u32>, String> {
    if !bytes.len().is_multiple_of(4) {
        return Err(format!(
            "SPIR-V byte length {} not multiple of 4",
            bytes.len()
        ));
    }
    let mut out = Vec::with_capacity(bytes.len() / 4);
    for &chunk in bytes.as_chunks::<4>().0 {
        out.push(u32::from_le_bytes(chunk));
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SpirvMetrics {
    pub words: u64,
    pub functions: u64,
    pub entry_insts: u64,
    pub total_insts: u64,
    pub locals: u64,
    pub loads: u64,
    pub stores: u64,
    pub calls: u64,
    pub branches: u64,
}

impl SpirvMetrics {
    pub fn add_assign(&mut self, other: Self) {
        self.words += other.words;
        self.functions += other.functions;
        self.entry_insts += other.entry_insts;
        self.total_insts += other.total_insts;
        self.locals += other.locals;
        self.loads += other.loads;
        self.stores += other.stores;
        self.calls += other.calls;
        self.branches += other.branches;
    }
}

pub fn analyze_spirv(words: &[u32]) -> SpirvMetrics {
    const OP_ENTRY_POINT: u16 = 15;
    const OP_FUNCTION: u16 = 54;
    const OP_FUNCTION_END: u16 = 56;
    const OP_FUNCTION_CALL: u16 = 57;
    const OP_VARIABLE: u16 = 59;
    const OP_LOAD: u16 = 61;
    const OP_STORE: u16 = 62;
    const OP_BRANCH: u16 = 249;
    const OP_BRANCH_CONDITIONAL: u16 = 250;
    const OP_SWITCH: u16 = 251;
    const STORAGE_CLASS_FUNCTION: u32 = 7;

    let mut m = SpirvMetrics {
        words: words.len() as u64,
        ..Default::default()
    };
    if words.len() < 5 {
        return m;
    }

    let mut entry_id: Option<u32> = None;
    let mut in_func = false;
    let mut in_entry = false;
    let mut i = 5;
    while i < words.len() {
        let head = words[i];
        let count = (head >> 16) as usize;
        let opcode = (head & 0xffff) as u16;
        if count == 0 || i + count > words.len() {
            break;
        }
        let inst = &words[i..i + count];
        match opcode {
            OP_ENTRY_POINT if inst.len() >= 3 => {
                if entry_id.is_none() {
                    entry_id = Some(inst[2]);
                }
            }
            OP_FUNCTION if inst.len() >= 3 => {
                m.functions += 1;
                in_func = true;
                in_entry = entry_id == Some(inst[2]);
            }
            OP_FUNCTION_END => {
                in_func = false;
                in_entry = false;
            }
            _ if in_func => {
                m.total_insts += 1;
                if in_entry {
                    m.entry_insts += 1;
                }
                match opcode {
                    OP_VARIABLE if inst.len() >= 4 && inst[3] == STORAGE_CLASS_FUNCTION => {
                        m.locals += 1;
                    }
                    OP_LOAD => m.loads += 1,
                    OP_STORE => m.stores += 1,
                    OP_FUNCTION_CALL => m.calls += 1,
                    OP_BRANCH | OP_BRANCH_CONDITIONAL | OP_SWITCH => m.branches += 1,
                    _ => {}
                }
            }
            _ => {}
        }
        i += count;
    }
    m
}
