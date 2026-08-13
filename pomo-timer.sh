#!/bin/bash
# pomo: pomodoro loop wrapped around timewarrior (macOS)
# usage: pomo <project> [work_minutes] [break_minutes]
# Work sessions are tracked under <project>, breaks under "<project> break".

pomo() {
  local project="${1:?usage: pomo <project> [work_min] [break_min]}"
  local work_min="${2:-25}"
  local break_min="${3:-5}"
  local choice

  # If you Ctrl-C mid-timer, make sure timew doesn't keep running forever
  trap 'timew stop >/dev/null 2>&1; echo "Session aborted."; trap - INT TERM; return 130' INT TERM

  while true; do
    echo "Working on '$project' for $work_min min..."
    timew start "$project"
    sleep $((work_min * 60))
    timew stop

    afplay /System/Library/Sounds/Glass.aiff &
    choice=$(osascript -e "display dialog \"Work session done! Take a $break_min minute break?\" with title \"Pomodoro\" buttons {\"Stop session\", \"Start break\"} default button \"Start break\"" 2>/dev/null)
    if [[ "$choice" != *"Start break"* ]]; then
      break
    fi

    echo "Break for $break_min min..."
    timew start break
    sleep $((break_min * 60))
    timew stop

    afplay /System/Library/Sounds/Glass.aiff &
    choice=$(osascript -e "display dialog \"Break over. Another round on '$project'?\" with title \"Pomodoro\" buttons {\"Stop session\", \"Start work\"} default button \"Start work\"" 2>/dev/null)
    if [[ "$choice" != *"Start work"* ]]; then
      break
    fi
  done

  trap - INT TERM
  echo "Session over. Today so far:"
  timew summary :day
}

pomo "$@"
