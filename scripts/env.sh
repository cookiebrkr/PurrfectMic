# Sourcear antes de usar cargo.
# Por defecto usa las rutas estandar de Cargo ($HOME/.cargo y ./target);
# se pueden redirigir con OPENKRISP_CARGO_HOME y OPENKRISP_TARGET_DIR.
export CARGO_HOME="${OPENKRISP_CARGO_HOME:-$HOME/.cargo}"
export CARGO_TARGET_DIR="${OPENKRISP_TARGET_DIR:-$PWD/target}"
