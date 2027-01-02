#[allow(dead_code)]
#[path = "support/backends.rs"]
mod backends;
#[path = "conformance/common.rs"]
mod common;

#[path = "conformance/array_declarators.rs"]
mod array_declarators;
#[path = "conformance/array_initializer_lists.rs"]
mod array_initializer_lists;
#[path = "conformance/arrays_too_large.rs"]
mod arrays_too_large;
#[path = "conformance/atomic_member_reads.rs"]
mod atomic_member_reads;
#[path = "conformance/atomics.rs"]
mod atomics;
#[path = "conformance/builtin_interfaces.rs"]
mod builtin_interfaces;
#[path = "conformance/callable_macro_boundary.rs"]
mod callable_macro_boundary;
#[path = "conformance/dialect_policy.rs"]
mod dialect_policy;
#[path = "conformance/fragment_output_written.rs"]
mod fragment_output_written;
#[path = "conformance/front_end_regressions.rs"]
mod front_end_regressions;
#[path = "conformance/global_constant_division.rs"]
mod global_constant_division;
#[path = "conformance/hlsl_zero_lod.rs"]
mod hlsl_zero_lod;
#[path = "conformance/image_atomics.rs"]
mod image_atomics;
#[path = "conformance/layout_values_past_u32.rs"]
mod layout_values_past_u32;
#[path = "conformance/legacy_texture_size.rs"]
mod legacy_texture_size;
#[path = "conformance/length_array_sizes.rs"]
mod length_array_sizes;
#[path = "conformance/local_constant_sizes.rs"]
mod local_constant_sizes;
#[path = "conformance/local_constants.rs"]
mod local_constants;
#[path = "conformance/overloads.rs"]
mod overloads;
#[path = "conformance/pack_compat.rs"]
mod pack_compat;
#[path = "conformance/signed_builtin_indices.rs"]
mod signed_builtin_indices;
#[path = "conformance/stage_local_reachability.rs"]
mod stage_local_reachability;
#[path = "conformance/uniform_initial_values.rs"]
mod uniform_initial_values;
