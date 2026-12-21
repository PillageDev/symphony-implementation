import { GitFork, MoreHorizontal, Pencil, Trash2 } from "lucide-react"
import { AlertDialog, ContextMenu, Dialog, DropdownMenu } from "radix-ui"
import { useState, type FormEvent, type ReactNode } from "react"
import { Button } from "./ui/button"
import { Input } from "./ui/input"

const actions = [
  { kind: "rename", label: "Rename", icon: Pencil },
  { kind: "fork", label: "Fork", icon: GitFork },
  { kind: "delete", label: "Delete", icon: Trash2 },
] as const

export type ThreadAction = typeof actions[number]["kind"]

export function ThreadActions({ title, disabled, onAction, children }: {
  title: string
  disabled: boolean
  onAction: (action: ThreadAction) => void
  children: ReactNode
}) {
  const [dropdownOpen, setDropdownOpen] = useState(false)

  function renderItems(Item: typeof ContextMenu.Item | typeof DropdownMenu.Item) {
    return actions.map(({ kind, label, icon: Icon }) => <Item key={kind} className="thread-menu-item"
      data-danger={kind === "delete"} onSelect={() => onAction(kind)}>
      <Icon size={15} aria-hidden="true" /> {label}
    </Item>)
  }

  return <ContextMenu.Root>
    <ContextMenu.Trigger asChild disabled={disabled}>
      <div className="thread-list-row" onKeyDown={(event) => {
        if (disabled || !(event.key === "ContextMenu" || (event.shiftKey && event.key === "F10"))) return
        event.preventDefault()
        setDropdownOpen(true)
      }}>
        {children}
        <DropdownMenu.Root open={dropdownOpen} onOpenChange={setDropdownOpen}>
          <DropdownMenu.Trigger asChild>
            <Button type="button" size="icon" variant="ghost" className="thread-row-actions"
              title="Thread actions" aria-label={`Actions for ${title}`} disabled={disabled}>
              <MoreHorizontal aria-hidden="true" />
            </Button>
          </DropdownMenu.Trigger>
          <DropdownMenu.Portal>
            <DropdownMenu.Content align="end" sideOffset={5} className="thread-menu" aria-label="Thread actions">
              {renderItems(DropdownMenu.Item)}
            </DropdownMenu.Content>
          </DropdownMenu.Portal>
        </DropdownMenu.Root>
      </div>
    </ContextMenu.Trigger>
    <ContextMenu.Portal>
      <ContextMenu.Content className="thread-menu" aria-label="Thread actions">
        {renderItems(ContextMenu.Item)}
      </ContextMenu.Content>
    </ContextMenu.Portal>
  </ContextMenu.Root>
}

export function ThreadActionDialog({ action, title, open, name, busy, error, onNameChange, onDismiss, onConfirm, onRestoreFocus }: {
  action: "rename" | "delete"
  title: string
  open: boolean
  name: string
  busy: boolean
  error: string
  onNameChange: (name: string) => void
  onDismiss: () => void
  onConfirm: () => void
  onRestoreFocus: () => void
}) {
  const guardClose = (next: boolean) => { if (!next && !busy) onDismiss() }
  const restoreFocus = (event: Event) => {
    event.preventDefault()
    onRestoreFocus()
  }
  if (action === "delete") return <AlertDialog.Root open={open} onOpenChange={guardClose}>
    <AlertDialog.Portal>
      <AlertDialog.Overlay className="thread-dialog-overlay" />
      <AlertDialog.Content className="thread-dialog" onCloseAutoFocus={restoreFocus}>
        <AlertDialog.Title>Delete thread?</AlertDialog.Title>
        <AlertDialog.Description>
          “{title}” and its saved messages and attachments will be deleted for everyone using this dashboard.
        </AlertDialog.Description>
        {error && <p role="alert" className="thread-dialog-error">{error}</p>}
        <div className="thread-dialog-buttons">
          <AlertDialog.Cancel asChild><Button type="button" variant="secondary" disabled={busy}>Cancel</Button></AlertDialog.Cancel>
          <Button type="button" variant="destructive" disabled={busy} onClick={onConfirm}>
            {busy ? "Deleting…" : "Delete thread"}
          </Button>
        </div>
      </AlertDialog.Content>
    </AlertDialog.Portal>
  </AlertDialog.Root>

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (name.trim() && !busy) onConfirm()
  }

  return <Dialog.Root open={open} onOpenChange={guardClose}>
    <Dialog.Portal>
      <Dialog.Overlay className="thread-dialog-overlay" />
      <Dialog.Content className="thread-dialog" onCloseAutoFocus={restoreFocus} aria-describedby={undefined}>
        <Dialog.Title>Rename thread</Dialog.Title>
        <form onSubmit={submit}>
          <label htmlFor="thread-rename">Thread name</label>
          <Input id="thread-rename" autoComplete="off" maxLength={96} required
            value={name} onChange={(event) => onNameChange(event.target.value)} />
          <div className="thread-dialog-buttons">
            <Dialog.Close asChild><Button type="button" variant="secondary">Cancel</Button></Dialog.Close>
            <Button type="submit" className="surface-action" disabled={!name.trim() || busy}>Save name</Button>
          </div>
        </form>
      </Dialog.Content>
    </Dialog.Portal>
  </Dialog.Root>
}
