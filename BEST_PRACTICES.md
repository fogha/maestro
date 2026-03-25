# Maestro Best Practices

This document outlines the coding standards and best practices enforced in the Maestro codebase.

## Rust Edition

**Standard**: Rust 2024 Edition

All crates use `edition = "2024"` in their `Cargo.toml`.

## Error Handling

### Library vs Application Errors

We use a two-tier error handling strategy:

#### `thiserror` for Library Code (`maestro-core`)

```rust
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file: {0}")]
    Io(#[from] std::io::Error),
    
    #[error("failed to parse config: {0}")]
    Parse(#[from] toml::de::Error),
    
    #[error("validation error: {0}")]
    Validation(String),
}
```

**Why**: Libraries should provide structured, typed errors that callers can match on and handle programmatically.

#### `anyhow` for Application Code (`maestrod`, `maestroctl`)

```rust
use anyhow::{Context, Result};

#[tokio::main]
async fn main() -> Result<()> {
    let config = Config::from_file(&cli.config)
        .with_context(|| format!("Failed to load config from {:?}", cli.config))?;
    
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("Failed to bind to {}", addr))?;
    
    Ok(())
}
```

**Why**: Applications prioritize helpful error messages for end users. `anyhow` provides automatic context chaining and type erasure.

### Unwrap Discipline

**Rule**: `.unwrap()` is prohibited in production code.

**Allowed**:
- Test code (anything inside `#[cfg(test)]` or `tests/` directory)
- Infallible operations that have been verified at compile time

**Instead of `.unwrap()`, use**:

#### 1. `.expect()` with descriptive messages

For operations that are logically infallible but Rust can't verify at compile time:

```rust
// ✅ Good: explains why this cannot fail
resp.headers_mut().insert(
    "cache-control",
    "no-cache".parse().expect("'no-cache' is valid header value"),
);

// ✅ Good: documents invariant
SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .expect("system time is after UNIX_EPOCH")

// ❌ Bad: no context if it fails
value.parse().unwrap()
```

#### 2. `?` operator for propagatable errors

When the error can be meaningfully handled by the caller:

```rust
// ✅ Good: let caller handle
let config = Config::from_file(&path)?;

// ✅ Good: add context
let listener = TcpListener::bind(&addr)
    .await
    .context("Failed to bind TCP listener")?;

// ❌ Bad: swallows error
let config = Config::from_file(&path).unwrap();
```

#### 3. Early returns with custom error messages

For validation or business logic:

```rust
if errors.is_empty() {
    return Ok(());
}

anyhow::bail!(
    "Config validation failed:\n{}",
    errors.iter()
        .map(|e| format!("  - {}", e))
        .collect::<Vec<_>>()
        .join("\n")
);
```

## Clippy Compliance

**Rule**: Code must pass `cargo clippy -- -D warnings` (warnings treated as errors).

Run before every commit:

```bash
cargo clippy --all-targets -- -D warnings
```

Common clippy suggestions we follow:

```rust
// ❌ Avoid: unnecessary let binding
let body = create_body();
body

// ✅ Prefer: direct return
create_body()

// ❌ Avoid: manual iteration
let mut sum = 0;
for x in &items {
    sum += x;
}

// ✅ Prefer: iterator methods
let sum: i32 = items.iter().sum();
```

## Zero-Cost Abstractions

**Rule**: Prefer iterators and closures over manual loops where they offer equal or better performance.

### Iterator Patterns

```rust
// ❌ Avoid: manual accumulation
let mut hash = OFFSET;
for b in s.as_bytes() {
    hash ^= *b as u64;
    hash = hash.wrapping_mul(PRIME);
}

// ✅ Prefer: functional fold
let hash = s.as_bytes().iter().fold(OFFSET, |hash, &b| {
    (hash ^ (b as u64)).wrapping_mul(PRIME)
});
```

**When to use manual loops**:
- Inside `async_stream::stream!` macros (iterator chains don't work with `yield`)
- When the loop body is complex and readability suffers
- When profiling shows the iterator version is slower (rare)

### Closure Patterns

```rust
// ❌ Avoid: collecting intermediate vec
let strs: Vec<_> = items.iter().map(|x| x.to_string()).collect();
for s in &strs {
    println!("{}", s);
}

// ✅ Prefer: iterator chaining
items.iter().map(|x| x.to_string()).for_each(|s| {
    println!("{}", s);
});
```

## Unsafe Code

**Rule**: `unsafe` blocks are prohibited unless accompanied by a thorough safety comment.

We currently have **zero** unsafe blocks in the codebase. If you need to add one:

```rust
// Safety: This is safe because:
//  1. The pointer is guaranteed non-null by the caller contract
//  2. The memory is valid for reads of size `len`
//  3. The memory will not be mutated during the lifetime 'a
unsafe {
    std::slice::from_raw_parts(ptr, len)
}
```

**When unsafe might be needed**:
- FFI bindings to C libraries
- Performance-critical code with profiling evidence
- Implementing low-level abstractions

**Always consider**:
- Can a safe abstraction achieve the same goal?
- Is the performance gain measurable and significant?
- Are the safety invariants clearly documented?

## Testing Standards

### Test Organization

```rust
// ✅ Unit tests: module-level
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_is_deterministic() {
        assert_eq!(stable_u64_hash("test"), stable_u64_hash("test"));
    }
}

// ✅ Integration tests: tests/ directory
// tests/api.rs
#[tokio::test]
async fn endpoint_returns_200() {
    let app = build_router(test_state());
    let resp = app.oneshot(req).await.unwrap();  // unwrap OK in tests
    assert_eq!(resp.status(), StatusCode::OK);
}
```

### Unwraps in Tests

`.unwrap()` is **allowed** in test code because:
- Tests should fail loudly with stack traces
- No need for graceful error recovery
- Shorter, clearer test code

```rust
#[tokio::test]
async fn test_streaming() {
    let engine = FakeEngine::new();
    let events: Vec<_> = engine.chat_stream(req, cancel)
        .collect()
        .await;  // unwrap() not needed - collect() returns Vec directly
    
    assert_eq!(events.len(), 5);
    
    // unwrap OK: we want the test to panic if this fails
    let json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["status"], "ok");
}
```

## Code Review Checklist

Before submitting a PR, verify:

- [ ] No `.unwrap()` in production code (only `.expect()` with messages or `?`)
- [ ] `cargo clippy -- -D warnings` passes
- [ ] `cargo test` passes
- [ ] No `unsafe` blocks (or if present, thorough safety comments)
- [ ] Iterators/closures used where they improve clarity
- [ ] Proper error types (`thiserror` for libraries, `anyhow` for apps)
- [ ] All public APIs documented with `///` doc comments
- [ ] Tests added for new functionality

## Dependencies Management

### Adding Dependencies

```toml
# ✅ Use specific features to minimize build times
tokio = { version = "1", features = ["time", "sync"] }

# ❌ Avoid: pulling in unnecessary features
tokio = { version = "1", features = ["full"] }
```

### Version Pinning

- **Libraries** (`maestro-core`): Use caret requirements (`"1.0"`)
- **Applications** (`maestrod`): Use exact versions or tilde requirements (`"=1.0.0"` or `"~1.0"`)

## Performance Considerations

### When to Optimize

1. **Profile first**: Use `cargo flamegraph` or `perf` to identify hotspots
2. **Measure**: Benchmark with `criterion` before and after
3. **Document**: Add comments explaining why the optimization was needed

### Known Zero-Cost Patterns

```rust
// ✅ Iterators: optimize to same assembly as loops
items.iter().filter(|x| x.is_valid()).map(|x| x.value).sum()

// ✅ Closures: inline away entirely
let doubled = items.iter().map(|x| x * 2);

// ✅ Zero-sized types: no runtime cost
struct PhantomData<T>;
```

## Documentation Standards

### Doc Comments

```rust
/// Calculate a stable FNV-1a hash of a string.
///
/// Unlike Rust's standard `Hash`, this hash is deterministic across runs,
/// making it suitable for test fixtures and deterministic token generation.
///
/// # Examples
///
/// ```
/// let hash1 = stable_u64_hash("hello");
/// let hash2 = stable_u64_hash("hello");
/// assert_eq!(hash1, hash2);
/// ```
pub fn stable_u64_hash(s: &str) -> u64 {
    // ...
}
```

### Code Comments

```rust
// ✅ Explain WHY, not WHAT
// Peek the first event to detect engine unavailability before sending SSE headers
let first = engine_stream.next().await;

// ❌ Avoid: narrating the code
// Get the next event from the stream
let first = engine_stream.next().await;
```

## Common Patterns

### Stream Drop Guards

```rust
// Capture permit and drop_guard in closure to keep them alive
let sse_stream = {
    let permit = permit;
    let drop_guard = drop_guard;
    sse_stream.map(move |item| {
        let _ = &permit;       // Force capture
        let _ = &drop_guard;   // Force capture
        item
    })
};
```

**Why**: Ensures resources are cleaned up when the stream ends, not when the handler function returns.

### Semaphore-Based Backpressure

```rust
let permit = state.semaphore.clone().try_acquire_owned()
    .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;

// Permit automatically released when dropped
// Keep alive by capturing in stream closure
```

### Peek-First-Event Pattern

```rust
let mut stream = engine.chat_stream(req, cancel);
let first = stream.next().await;

// Check for early errors before committing to SSE
if let Some(StreamEvent::Error(e)) = &first {
    return error_response(503, &e.message);
}

// Chain first event back into stream
let full_stream = stream::once(async { first.unwrap() }).chain(stream);
```

## Git Workflow

### Commit Messages

```
feat: add backpressure with semaphore-based admission control

- Reject requests when max_active_streams exceeded
- Return 429 with descriptive error message
- Add integration test for overload scenario
```

### Branch Naming

- `feat/feature-name` - New features
- `fix/bug-description` - Bug fixes
- `refactor/what-changed` - Code refactoring
- `docs/what-documented` - Documentation updates

## Summary

Following these practices ensures:

1. **Safety**: No unwraps mean no unexpected panics in production
2. **Maintainability**: Clear error messages and types aid debugging
3. **Performance**: Zero-cost abstractions give clarity without speed penalty
4. **Quality**: Clippy catches common mistakes before code review
5. **Consistency**: All contributors follow the same standards
