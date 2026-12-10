//! Observations of WebView microphone capture, not an OS grant.
//!
//! Only a success outlives the process (config `microphone_capture_ok`): a
//! restart, an update included, starts from "granted" when the last capture
//! worked, instead of warning "not yet checked" about a microphone that works.

#[cfg_attr(not(windows), allow(dead_code))]
pub struct CaptureMicrophoneState {
  status: &'static str,
}

impl Default for CaptureMicrophoneState {
  fn default() -> Self {
    Self { status: "unknown" }
  }
}

#[cfg_attr(not(windows), allow(dead_code))]
impl CaptureMicrophoneState {
  /// The state a new process starts in, from the saved `microphone_capture_ok`.
  pub fn from_last_capture(ok: bool) -> Self {
    Self { status: if ok { "granted" } else { "unknown" } }
  }

  /// Whether the current observation is the one worth remembering across restarts.
  pub fn capture_ok(&self) -> bool {
    self.status == "granted"
  }

  pub fn status(&self) -> &'static str {
    self.status
  }

  pub fn report(&mut self, outcome: &str) -> Result<bool, String> {
    let status = match outcome {
      "ok" => "granted",
      "denied" => "denied",
      "no-device" => "unavailable",
      "error" => "error",
      "unknown" => "unknown",
      _ => return Err("Invalid microphone capture outcome".into()),
    };
    let changed = self.status != status;
    self.status = status;
    Ok(changed)
  }

  pub fn reset(&mut self) -> bool {
    let changed = self.status != "unknown";
    self.status = "unknown";
    changed
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_new_process_starts_unknown() {
    assert_eq!(CaptureMicrophoneState::default().status(), "unknown");
  }

  #[test]
  fn a_remembered_success_starts_granted() {
    let state = CaptureMicrophoneState::from_last_capture(true);
    assert_eq!(state.status(), "granted");
    assert!(state.capture_ok());
    assert_eq!(CaptureMicrophoneState::from_last_capture(false).status(), "unknown");
  }

  #[test]
  fn only_a_success_is_remembered() {
    let mut state = CaptureMicrophoneState::from_last_capture(true);
    for outcome in ["denied", "no-device", "error", "unknown"] {
      state.report(outcome).unwrap();
      assert!(!state.capture_ok(), "outcome={outcome}");
      state.report("ok").unwrap();
      assert!(state.capture_ok());
    }
    assert!(state.reset());
    assert!(!state.capture_ok());
  }

  #[test]
  fn capture_outcomes_map_to_distinct_statuses() {
    for (outcome, expected) in [
      ("ok", "granted"),
      ("denied", "denied"),
      ("no-device", "unavailable"),
      ("error", "error"),
      ("unknown", "unknown"),
    ] {
      let mut state = CaptureMicrophoneState::default();
      state.report(outcome).unwrap();
      assert_eq!(state.status(), expected, "outcome={outcome}");
    }
  }

  #[test]
  fn repeated_observations_do_not_emit_duplicate_changes() {
    let mut state = CaptureMicrophoneState::default();
    assert!(!state.report("unknown").unwrap());
    assert!(state.report("denied").unwrap());
    assert!(!state.report("denied").unwrap());
  }

  #[test]
  fn successful_capture_recovers_every_failure() {
    for outcome in ["denied", "no-device", "error"] {
      let mut state = CaptureMicrophoneState::default();
      state.report(outcome).unwrap();
      assert!(state.report("ok").unwrap());
      assert_eq!(state.status(), "granted");
    }
  }

  #[test]
  fn invalid_observation_is_rejected_without_changing_state() {
    let mut state = CaptureMicrophoneState::default();
    state.report("denied").unwrap();
    for invalid in ["", "granted", "OK", "ok ", "NotAllowedError"] {
      assert!(state.report(invalid).is_err());
      assert_eq!(state.status(), "denied");
    }
  }

  #[test]
  fn opening_settings_invalidates_observation_and_allows_retry() {
    let mut state = CaptureMicrophoneState::default();
    state.report("denied").unwrap();
    assert!(state.reset());
    assert_eq!(state.status(), "unknown");
    assert!(!state.reset());
    assert!(state.report("ok").unwrap());
    assert_eq!(state.status(), "granted");
  }
}
