// AI-hint: pyo3 surface of mios-argval: JSON text in, reject message (or None) out; the Python shim owns degrade-open.
// AI-related: usr/lib/mios/agent-pipe/mios_argval.py
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use serde_json::Value;

fn parse(s: &str) -> PyResult<Value> {
    serde_json::from_str(s).map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction]
fn validate_enum_args(
    catalog: &str,
    synonyms: &str,
    tool: &str,
    args: &str,
) -> PyResult<Option<String>> {
    Ok(crate::validate_enum_args(
        &parse(catalog)?,
        &parse(synonyms)?,
        tool,
        &parse(args)?,
    ))
}

#[pyfunction]
fn arg_with_synonyms(synonyms: &str, tool: &str, canonical: &str, args: &str) -> PyResult<String> {
    Ok(crate::arg_with_synonyms(&parse(synonyms)?, tool, canonical, &parse(args)?).to_string())
}

#[pymodule]
fn mios_argval_native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(validate_enum_args, m)?)?;
    m.add_function(wrap_pyfunction!(arg_with_synonyms, m)?)?;
    Ok(())
}
