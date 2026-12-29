"""Minimal AppKiln Python GUI starter.

Uses `customtkinter` when available and gracefully falls back to stdlib
`tkinter` so the starter runs instantly offline with zero extra wheels.
"""

from __future__ import annotations

import json
from pathlib import Path

DATA_DIR = Path(__file__).resolve().parent / "data"
STATE_FILE = DATA_DIR / "state.json"


def load_count() -> int:
    try:
        raw = json.loads(STATE_FILE.read_text(encoding="utf-8"))
        return int(raw.get("count", 0))
    except (OSError, ValueError, TypeError):
        return 0


def save_count(count: int) -> None:
    DATA_DIR.mkdir(parents=True, exist_ok=True)
    STATE_FILE.write_text(json.dumps({"count": count}, indent=2), encoding="utf-8")


def run_customtkinter() -> None:
    import customtkinter as ctk

    ctk.set_appearance_mode("system")
    app = ctk.CTk()
    app.title("Blank Python GUI")
    app.geometry("720x520")

    state = {"count": load_count()}

    ctk.CTkLabel(
        app,
        text="Blank Python GUI",
        font=ctk.CTkFont(size=22, weight="bold"),
    ).pack(pady=(48, 12))

    ctk.CTkLabel(
        app,
        text="Running with CustomTkinter. Customize this window with AppKiln.",
    ).pack(pady=(0, 24))

    label = ctk.CTkLabel(app, text=f"Count: {state['count']}")
    label.pack(pady=8)

    def increment() -> None:
        state["count"] += 1
        save_count(state["count"])
        label.configure(text=f"Count: {state['count']}")

    ctk.CTkButton(app, text="Increment", command=increment).pack(pady=12)
    app.mainloop()


def run_tkinter() -> None:
    import tkinter as tk
    from tkinter import ttk

    app = tk.Tk()
    app.title("Blank Python GUI")
    app.geometry("720x520")

    state = {"count": load_count()}

    frame = ttk.Frame(app, padding=32)
    frame.pack(fill="both", expand=True)

    ttk.Label(frame, text="Blank Python GUI", font=("Segoe UI", 18, "bold")).pack(
        pady=(24, 12)
    )
    ttk.Label(
        frame,
        text="Running with stdlib Tkinter fallback. Install customtkinter for modern styling.",
    ).pack(pady=(0, 24))

    label = ttk.Label(frame, text=f"Count: {state['count']}")
    label.pack(pady=8)

    def increment() -> None:
        state["count"] += 1
        save_count(state["count"])
        label.configure(text=f"Count: {state['count']}")

    ttk.Button(frame, text="Increment", command=increment).pack(pady=12)
    app.mainloop()


def main() -> None:
    try:
        import customtkinter  # noqa: F401
    except ImportError:
        run_tkinter()
    else:
        run_customtkinter()


if __name__ == "__main__":
    main()
