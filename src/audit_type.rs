//! Audit types. Every log row carries its type, and the gate compares only
//! rows of one type. A type is a name, a one-line summary, and whether this
//! tool implements it yet; what a type measures is its `qpass.toml` (metrics,
//! natives, parsers), not code here. Adding a type is one row in this table,
//! plus its natives or parsers if it needs new ones (see the README).

pub struct AuditType {
    pub id: &'static str,
    pub summary: &'static str,
    /// False for a reserved type: a config may name it and its metrics still
    /// run, and the run notes that the type is not implemented.
    pub implemented: bool,
}

pub const AUDIT_TYPES: &[AuditType] = &[
    AuditType {
        id: "software",
        summary: "source, build, tests, panic sites, coupling and binaries of a code repository",
        implemented: true,
    },
    AuditType {
        id: "model",
        summary: "served models, quantization and kernels, judged on evals",
        implemented: false,
    },
    AuditType {
        id: "ui",
        summary: "an app's user interface: bundle size, startup, frame time, accessibility",
        implemented: false,
    },
];

pub fn find(id: &str) -> Option<&'static AuditType> {
    AUDIT_TYPES.iter().find(|kind| kind.id == id)
}
