import { Component, type ReactNode } from "react";

interface GraphErrorBoundaryProps {
  /** Called once when the wrapped view fails, for example when WebGL is unavailable. */
  onError: (error: unknown) => void;
  children: ReactNode;
}

/**
 * Keeps a failing graph view (a chunk that will not load, a WebGL context that will not
 * start) from unmounting the whole app. It renders nothing after a failure and reports it,
 * so the caller can switch to a view that works.
 */
export class GraphErrorBoundary extends Component<GraphErrorBoundaryProps, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  componentDidCatch(error: unknown) {
    this.props.onError(error);
  }

  render() {
    return this.state.failed ? null : this.props.children;
  }
}
