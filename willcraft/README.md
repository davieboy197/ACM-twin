# WillCraft Global

An all-in-one will builder starter kit (Flutter).

## What it is

WillCraft Global is a mobile app that helps a user build their will,
section by section, with an AI helper (AI Assistant) to answer basic
questions along the way.

### Will sections (home page)

- **Personal Details** — your basic information
- **Executors & Trustees** — who will carry out your will
- **Beneficiaries** — who gets your assets
- **Funeral Wishes** — your wishes after death
- **Digital Assets** — social media, crypto, online accounts
- **Little Secret** — a message for someone special
- **Service Legacy** — for armed forces, police, or fire services

### AI Assistant — AI helper

A floating "Ask AI Assistant" button opens the AI helper screen, where
the user can type a question (e.g. "Who can be my executor?").
AI Assistant currently answers from a small built-in set of canned
responses (executor, guardian, witness) and replies that it is
still learning for anything else. It is not connected to a live
AI model.

### Service Legacy

A dedicated screen for armed forces, police, and fire services —
special privileged wills and legacy planning. This screen is
currently "Coming Soon" with no content behind it yet.

## How to run it

Requires Flutter (SDK 3.0.0 or later). Flutter is **not** installed
on this machine, so the app has not been run or analysed here.

```bash
cd willcraft
flutter pub get
flutter run
```

## Starter-kit status — what is not built yet

- **The builder screen is a placeholder.** Tapping any section opens
  the same builder screen, which only says "Let's craft your
  legacy..." and notes that the full form logic connects there.
  There is no form logic yet: no personal-details form, no
  executor/beneficiary entry, no saving, and no generated will
  document.
- **Service Legacy is "Coming Soon".** The screen exists but has
  no functionality.
- **AI Assistant is canned responses only.** Only the executor, guardian
  and witness keywords are answered; everything else gets the
  "still learning" reply. No live AI is wired in.
- **The Poppins font is referenced but not bundled.** `main.dart`
  sets `fontFamily: 'Poppins'`, but no font files are included.
  Add the font assets to `pubspec.yaml` or remove that line.
- The `Section.isSelected` flag and the `LawFirmClient` model exist
  in the code but are not used by any screen yet.

## Files

- `lib/main.dart` — the whole app (all screens, models and AI Assistant),
  exactly as supplied.
- `pubspec.yaml` — Flutter project file, app name `willcraft_global`.

## Keeping it local

This project is kept in this workspace only. It has not been
published to GitHub or pushed anywhere.
