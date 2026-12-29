//! The problems a validation collects.
/// Severity matching `ProblemReporter.Warning` vs `ProblemReporter.Error`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationProblem {
    pub severity: Severity,
    pub path: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ValidationReport {
    pub problems: Vec<ValidationProblem>,
}

impl ValidationReport {
    pub fn has_errors(&self) -> bool {
        self.problems.iter().any(|p| p.severity == Severity::Error)
    }

    pub fn has_warnings(&self) -> bool {
        self.problems
            .iter()
            .any(|p| p.severity == Severity::Warning)
    }

    pub fn has_any_problems(&self) -> bool {
        !self.problems.is_empty()
    }

    pub fn warnings(&self) -> impl Iterator<Item = &ValidationProblem> {
        self.problems
            .iter()
            .filter(|p| p.severity == Severity::Warning)
    }

    pub fn errors(&self) -> impl Iterator<Item = &ValidationProblem> {
        self.problems
            .iter()
            .filter(|p| p.severity == Severity::Error)
    }

    pub(super) fn report(&mut self, severity: Severity, path: &str, message: String) {
        self.problems.push(ValidationProblem {
            severity,
            path: path.to_owned(),
            message,
        });
    }
}
