import { Component, type ComponentChildren } from 'preact';
import { SettingsContext } from '../settings';

/**
 * Keeps one broken view from blanking the page. The session itself lives in the
 * daemon, so trying again (or reloading) picks up where it was.
 *
 * `resetKey` is what the view is showing: moving on to something else clears the
 * failure without asking.
 */
export class ErrorBoundary extends Component<{ children: ComponentChildren; resetKey?: unknown; class?: string }, { error: Error | null }> {
  static contextType = SettingsContext;
  state = { error: null as Error | null };

  static getDerivedStateFromError(error: unknown) {
    return { error: error instanceof Error ? error : new Error(String(error)) };
  }

  componentDidCatch(error: unknown) { console.error('[webui] view failed to render', error); }

  componentDidUpdate(previous: { resetKey?: unknown }) {
    if (this.state.error && previous.resetKey !== this.props.resetKey) this.setState({ error: null });
  }

  render() {
    const { error } = this.state;
    if (!error) return this.props.children;
    const { t } = this.context;
    return <div class={`view-failed${this.props.class ? ` ${this.props.class}` : ''}`} role="alert">
      <h2>{t('failure.title')}</h2>
      <p>{t('failure.body')}</p>
      <pre>{error.message}</pre>
      <div class="view-failed-actions">
        <button type="button" class="btn btn-primary" onClick={() => this.setState({ error: null })}>{t('failure.retry')}</button>
        <button type="button" class="btn" onClick={() => window.location.reload()}>{t('failure.reload')}</button>
      </div>
    </div>;
  }
}
