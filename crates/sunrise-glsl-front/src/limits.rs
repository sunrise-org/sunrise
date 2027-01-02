#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InterfaceLimits {
    pub inter_stage_variables: u32,
    pub vertex_attributes: u32,
    pub fragment_outputs: u32,
}

impl InterfaceLimits {
    pub const WGPU_DEFAULT: Self = Self {
        inter_stage_variables: 16,
        vertex_attributes: 16,
        fragment_outputs: 8,
    };

    pub const DEVICELESS: Self = Self {
        inter_stage_variables: 32,
        vertex_attributes: 32,
        fragment_outputs: 8,
    };
}

impl Default for InterfaceLimits {
    fn default() -> Self {
        Self::WGPU_DEFAULT
    }
}

/// Memory, work, nesting, and output caps keeping untrusted inputs safe on a 2 MiB debug stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_source_bytes: usize,
    pub max_expanded_bytes: usize,
    pub max_include_depth: usize,
    /// One unit pays for a text byte or a token or recursion-suppression slot operation.
    pub max_macro_work: usize,
    pub max_macro_call_lines: usize,
    pub max_macro_arg_depth: usize,
    pub max_condition_depth: usize,
    pub max_tokens: usize,
    pub max_ast_nodes: usize,
    pub max_parse_depth: usize,
    pub max_type_depth: usize,
    pub max_type_size: u64,
    pub max_eval_steps: usize,
    pub max_monomorphizations: usize,
    pub max_samplers_per_stage: u32,
    pub max_workgroups_per_dim: u32,
    pub max_geometry_vertices: u32,
    pub max_diagnostics: usize,
    pub interface: InterfaceLimits,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_source_bytes: 2 * 1024 * 1024,
            max_expanded_bytes: 8 * 1024 * 1024,
            max_include_depth: 16,
            max_macro_work: 4 * 1024 * 1024,
            max_macro_call_lines: 64,
            max_macro_arg_depth: 128,
            max_condition_depth: 64,
            max_tokens: 512 * 1024,
            max_ast_nodes: 256 * 1024,
            max_parse_depth: 128,
            max_type_depth: 32,
            max_type_size: i32::MAX as u64,
            max_eval_steps: 65_536,
            max_monomorphizations: 256,
            max_samplers_per_stage: 16,
            max_workgroups_per_dim: 65_535,
            max_geometry_vertices: 256,
            max_diagnostics: 64,
            interface: InterfaceLimits::WGPU_DEFAULT,
        }
    }
}
