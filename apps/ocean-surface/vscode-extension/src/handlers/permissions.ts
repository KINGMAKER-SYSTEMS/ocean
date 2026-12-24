import * as vscode from "vscode";
import type {
  RequestPermissionRequest,
  RequestPermissionResponse,
} from "@agentclientprotocol/sdk";
import { log } from "../logger";

export class PermissionHandler {
  async requestPermission(
    params: RequestPermissionRequest,
  ): Promise<RequestPermissionResponse> {
    const config = vscode.workspace.getConfiguration("ocean");
    const autoApprove = config.get<string>("autoApprovePermissions", "ask");
    const call = params.toolCall?.title ?? "Permission request";
    const lines = call.split("\n");
    const ocean = params._meta?.ocean as { person_required?: boolean } | undefined;
    const personRequired = ocean?.person_required === true;
    log(`requestPermission: ${lines[0]} (autoApprove=${autoApprove})`);

    if (autoApprove === "allowAll" && !personRequired) {
      const allowOption = params.options.find(
        (option) => option.kind === "allow_once" || option.kind === "allow_always",
      );
      if (allowOption) {
        return {
          outcome: { outcome: "selected", optionId: allowOption.optionId },
        };
      }
    }

    if (personRequired) {
      await showCall(params.toolCall.toolCallId, call);
    }

    // Enter picks the first option, so a stray Enter must not allow the call.
    const options = personRequired ? [...params.options].reverse() : params.options;
    const items = options.map((option) => ({
      label: `${option.kind.startsWith("allow") ? "$(check)" : "$(x)"} ${option.name}`,
      description: option.kind,
      optionId: option.optionId,
    }));

    const selection = await vscode.window.showQuickPick(items, {
      placeHolder: personRequired
        ? "Read the whole call in the editor, then answer"
        : lines.join(" · "),
      title: "Ocean agent permission",
      ignoreFocusOut: true,
    });

    if (!selection) {
      return { outcome: { outcome: "cancelled" } };
    }

    return {
      outcome: { outcome: "selected", optionId: selection.optionId },
    };
  }
}

/** Open the call read-only: an editor scrolls, a prompt cuts long text. */
async function showCall(id: string, call: string): Promise<void> {
  const scheme = "ocean-approval";
  const provider = vscode.workspace.registerTextDocumentContentProvider(scheme, {
    provideTextDocumentContent: () => call,
  });
  try {
    const uri = vscode.Uri.from({ scheme, path: `/${id}/Approval` });
    await vscode.window.showTextDocument(uri, { preserveFocus: true });
  } finally {
    provider.dispose();
  }
}
