# Keybindings

The bottom line of the screen shows the most useful keys of the current view, and `?` opens the
full list for it. Letters with `Shift` filter or group, plain letters open or jump.

## Everywhere

| Key | Action |
|---|---|
| `F1` to `F5` | Overview, Bulletins, Browser, Events, Tracer |
| `↑` `↓` `PgUp` `PgDn` `Home` `End` | Move the selection or scroll |
| `←` `→` | Move to the side, close or open a tree node |
| `Enter` | Open, activate or submit |
| `Esc` | Leave the pane, cancel, close |
| `Tab` / `Shift+Tab` | Next / previous pane |
| `Shift+←` / `Shift+→` | Back / forward in the history |
| `g` | Go to the selected thing in another tab |
| `Shift+F` | Find a component by name |
| `Shift+K` | Switch the cluster context |
| `?` | Help |
| `q`, `Ctrl+C`, `Ctrl+Q` | Quit (`q` is a letter while you type) |
| `F12` | Write the active keys and polling state to the log |

While you type in a filter, the predicate or the UUID field, `Ctrl+V` pastes and `Ctrl+X` cuts.

Most windows also have these keys:

| Key | Action |
|---|---|
| `/` | Search, `Enter` keeps the search, `Esc` clears it |
| `n` / `Shift+N` | Next / previous match |
| `c` | Copy the selected value |
| `r` | Load again |

## Find

Type to filter, `↑` `↓` to select, `Enter` to open the component in the Browser. Start with one of
these words to narrow the list:

| Word | Shows |
|---|---|
| `:proc` `:pg` `:cs` `:conn` | Processors, process groups, controller services, connections |
| `:in` `:out` `:rpg` | Input ports, output ports, remote process groups |
| `:drift` | Versioned groups that are not up to date |
| `:stale` `:modified` `:syncerr` | Only those with a newer version, local changes or a sync error |

## Overview

| Key | Action |
|---|---|
| `t` | Open the reporting tasks |

In the reporting tasks, `Enter` moves into the details. There it opens the parameter context or the
bulletin of the selected row. `/` filters the list.

## Bulletins

| Key | Action |
|---|---|
| `1` `2` `3` | Show or hide errors, warnings, infos |
| `Shift+T` | Next component type |
| `Shift+G` | Next grouping |
| `Shift+M` | Mute the selected source |
| `Shift+R` | Clear all filters |
| `/` | Filter by text |
| `p` | Pause or resume scrolling |
| `i` | Details |
| `c` | Copy the message |
| `Enter` | Open the component in the Browser |

## Browser

| Key | Action |
|---|---|
| `r` | Refresh, on a connection also list its queue again |
| `c` | Copy the id or the selected value |
| `p` | Properties, or the parameter context of a process group |
| `a` | Action history |
| `m` | Version control of a process group |
| `u` | Access: who can do what |
| `w` | Watch the events of this component |

| Where | Key | Action |
|---|---|---|
| Queue of a connection | `Tab` | Move into the list |
| | `i` | Attributes of the flowfile |
| | `t` | Trace the flowfile |
| | `c` | Copy the flowfile UUID |
| | `/` | Filter by filename |
| Version control | `e` | Show or hide bundle changes |
| Parameter context | `t` | Group by context |
| | `s` | Show overridden values |
| | `u` | Show who uses it |
| Action history | `Enter` | Show or hide the details of an action |
| Access | `Enter` | Open the selected user or group |

## Events

| Key | Action |
|---|---|
| `Shift+D` `Shift+T` `Shift+S` `Shift+U` `Shift+A` | Edit time, types, source, UUID, attributes |
| `Enter`, `r` | Run the query |
| `↓` | Move into the results |
| `g` | Trace the selected event, or open its component |
| `Shift+N` | Clear filters and results |
| `Shift+R` | Reset the filters |
| `Shift+L` | Raise the limit from 500 to 5000 results |
| `w` | Watch new events |

While watching:

| Key | Action |
|---|---|
| `w` | Edit the predicate, `Enter` starts, `Esc` leaves the field |
| `p` | Stop or start |
| `Shift+C` | Clear the list |
| `Esc` | Stop watching, asks first when there are matches |

## Tracer

| Key | Action |
|---|---|
| `Enter` | Trace the UUID, or open the selected event |
| `d` | Attributes: all or only changed |
| `i` | Open the content viewer |
| `s` | Save the content to a new file |
| `r` | Load the lineage again |
| `c` | Copy the UUID or the attribute |
| `w` | Watch the events of this component |

In the content viewer:

| Key | Action |
|---|---|
| `Tab`, `1` `2` `3` | Input, Output, Diff |
| `Ctrl+↓` / `Ctrl+↑` | Next / previous change |
| `/`, `n`, `Shift+N` | Search |
| `s` | Save the content to a new file |
