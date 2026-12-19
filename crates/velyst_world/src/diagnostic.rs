use std::fmt;

use ecow::EcoString;
use typst::diag::{Severity, SourceDiagnostic};
use typst::syntax::{DiagSpan, FileId, VirtualRoot, is_newline};
use typst::{World, WorldExt};

use crate::TypstWorld;

/// A Typst error or warning, located in the project's own files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub message: EcoString,
    /// Its location in the project's files: where it was raised, or,
    /// for one raised in a package, the call site in the project
    /// that led to it.
    pub location: Option<Location>,
    /// Where it was raised, when that is not its location.
    pub raised_in: Option<Location>,
    pub hints: Vec<EcoString>,
    /// The diagnostic Typst raised, with its spans and trace, for an
    /// app that locates it by rules of its own.
    pub typst: SourceDiagnostic,
}

/// A place in a file, with the text of its line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub file: FileId,
    /// 1-based.
    pub line: usize,
    /// 1-based.
    pub column: usize,
    pub text: EcoString,
}

impl TypstWorld<'_> {
    pub fn diagnose(
        &self,
        diagnostic: &SourceDiagnostic,
    ) -> Diagnostic {
        diagnose(self, diagnostic)
    }
}

/// Locates `diagnostic` in the sources `world` provides.
pub(crate) fn diagnose(
    world: &dyn World,
    diagnostic: &SourceDiagnostic,
) -> Diagnostic {
    let raised = locate(world, diagnostic.span);
    let in_project = |location: &Location| {
        matches!(location.file.root(), VirtualRoot::Project)
    };
    // The trace is ordered innermost call first, so the first point
    // in the project is the call site nearest to where it was raised.
    let location = raised.clone().filter(in_project).or_else(|| {
        diagnostic.trace.iter().find_map(|point| {
            locate(world, point.span.into()).filter(in_project)
        })
    });
    let raised_in =
        raised.filter(|raised| location.as_ref() != Some(raised));
    Diagnostic {
        severity: diagnostic.severity,
        message: diagnostic.message.clone(),
        location,
        raised_in,
        hints: diagnostic
            .hints
            .iter()
            .map(|hint| hint.v.clone())
            .collect(),
        typst: diagnostic.clone(),
    }
}

fn locate(world: &dyn World, span: DiagSpan) -> Option<Location> {
    let file = span.id()?;
    let source = world.source(file).ok()?;
    let range = world.range(span)?;
    let lines = source.lines();
    let (line, column) = lines.byte_to_line_column(range.start)?;
    // Typst's lines, which also end at a lone `\r` or a Unicode line
    // separator.
    let text = source.text()[lines.line_to_range(line)?]
        .trim_end_matches(is_newline);
    Some(Location {
        file,
        line: line + 1,
        column: column + 1,
        text: text.into(),
    })
}

/// Formatted like compiler output:
///
/// ```text
/// error: expected expression
///   --> /main.typ:2:13
///    | #let y = (1 +
///   raised in @preview/cetz:0.5.3/src/draw.typ:10:2
///   hint: ...
/// ```
impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let severity = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        write!(f, "{severity}: {}", self.message)?;
        if let Some(location) = &self.location {
            write!(f, "\n  --> {location}\n   | {}", location.text)?;
        }
        if let Some(raised_in) = &self.raised_in {
            write!(f, "\n  raised in {raised_in}")?;
        }
        for hint in &self.hints {
            write!(f, "\n  hint: {hint}")?;
        }
        Ok(())
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = self.file.vpath().get_with_slash();
        match self.file.root() {
            VirtualRoot::Package(spec) => write!(f, "{spec}{path}")?,
            _ => write!(f, "{path}")?,
        }
        write!(f, ":{}:{}", self.line, self.column)
    }
}
