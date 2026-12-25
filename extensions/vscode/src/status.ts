import * as vscode from 'vscode';
import type { DaemonStatus } from './daemon/process';

function serviceDetails({ port, health, binary }: DaemonStatus): string[] {
  const lines = [vscode.l10n.t('Daemon {0} · Port {1}', health.version, String(port))];
  if (!binary) return [...lines, vscode.l10n.t('Source unverified')];
  switch (binary.source) {
    case 'global': lines.push(vscode.l10n.t('Global AtomCode')); break;
    case 'configured': lines.push(vscode.l10n.t('User-configured executable')); break;
    case 'standalone': lines.push(vscode.l10n.t('Standalone daemon')); break;
    case 'bundled': lines.push(vscode.l10n.t('Bundled daemon')); break;
  }
  lines.push(vscode.l10n.t('Matching file: {0}', binary.path));
  const reason = binary.fallback;
  if (typeof reason === 'object') {
    lines.push(vscode.l10n.t('Global version {0} differs from bundled version {1}.', reason.globalVersion, health.version));
  } else if (reason === 'missing') {
    lines.push(vscode.l10n.t('Global AtomCode was not found.'));
  } else if (reason === 'unavailable') {
    lines.push(vscode.l10n.t('Could not connect to the global daemon.'));
  } else if (reason === 'unverified') {
    lines.push(vscode.l10n.t('Could not verify that the global version matches.'));
  }
  return lines;
}

export class StatusBarManager {
  private item: vscode.StatusBarItem;
  private _model = '';
  private status?: DaemonStatus;

  constructor() {
    this.item = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Right, 100);
    this.item.command = 'atomcode.openPreferredLocation';
    this.update();
    this.item.show();
  }

  setModel(model: string) {
    this._model = model;
    this.update(this.status);
  }

  update(status?: DaemonStatus) {
    this.status = status;
    if (status) {
      this.item.text = '$(hubot) AtomCode';
      const title = this._model
        ? vscode.l10n.t('AtomCode: Connected ({model})', { model: this._model })
        : vscode.l10n.t('AtomCode: Connected');
      this.item.tooltip = [title, ...serviceDetails(status)].join('\n');
    } else {
      this.item.text = '$(hubot) AtomCode ○';
      this.item.tooltip = vscode.l10n.t('AtomCode: Not connected — click to retry');
    }
  }

  dispose() { this.item.dispose(); }
}
