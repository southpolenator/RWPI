# Network › Ports

When a server reports “address already in use”, open **Network › Ports** and
enter the number in **IP / Local port**. The default view lists TCP listeners on
every local address. No administrator rights or RWPI service are required.

## Find the owner of port 3000

For example, searching for `3000` could show the first row below. Choose
**All** under **Show** (or **Filter › All** in a narrower window) to
include established connections and UDP sockets too.

| Local port | Local address | Protocol | IP | State | Scope | Remote address | Remote port | Process | PID |
| ---: | --- | --- | --- | --- | --- | --- | ---: | --- | ---: |
| 3000 | 127.0.0.1 | TCP | IPv4 | Listening | Loopback | – | – | node.exe | 8420 |
| 3000 | 127.0.0.1 | TCP | IPv4 | Established | Loopback | 127.0.0.1 | 52018 | node.exe | 8420 |
| 3000 | :: | UDP | IPv6 | Bound | All interfaces | – | – | agent.exe | 9524 |

Select a row to see its executable path and, when available under your
privacy settings, the command line. This helps distinguish projects running
the same executable. After stopping the server, use the refresh button to
check whether the listener disappeared. Automatic refresh follows Network's
update speed.

## Filter and sort

As you narrow the window, **Resolve hostnames** and **Columns** switch
to icons and the filter labels shorten. Hover over a short label for
the full setting. When the dropdowns no longer fit, open **Filter** to
see or change any of the four settings. Resizing preserves your selections.

- **IP / Local port** accepts an IP fragment, full address or local port.
  Digits search both IP addresses and match the local port exactly.
  For example, `192` finds `192.168.12.70` as well as local port 192.
  Port 1920 and remote port 192 alone do not match. The table highlights
  matching text in both addresses and any exact match in **Local port**.
  To search either address, type a fragment such as `192.0.`, `.2.5` or
  `DB8::`. Matches can occur anywhere and ignore case. For example,
  `192.0.2.5` matches both `192.0.2.5` and `192.0.2.50`.
  Use `fe80::2%4` to match one interface or `fe80::2` to match any interface.
  Choose **All** to include remote connections when starting from the
  default listener view. Clear the field to remove the search.
- **Show** offers **Listening TCP ports**, **Established**, **Loopback**
  and **All**. Presets reset the four dropdown filters and keep the
  search and any selected owner.
- **Protocol**, **IP**, **Scope** and **State** accept multiple values.
  A row must match each dropdown, and any selected value within it.
  Choose **All** in a dropdown to clear that restriction. Choosing UDP
  clears a TCP-only state filter. UDP endpoints appear as **Bound**.
- **Scope** describes the local address. **Loopback** covers `127.0.0.0/8`
  and `::1`, including IPv4 loopback mapped into IPv6. **All interfaces**
  covers wildcard bindings (`0.0.0.0` and `::`). **Specific address**
  covers other addresses such as a LAN address. A wildcard listener can
  occupy a port on localhost too. This view cannot determine firewall
  permissions or whether another machine can reach a listener.
- Click a column heading to sort and click again to reverse. Local and
  remote addresses and ports sort independently. Addresses retain IPv6
  scope IDs. The IP column describes the address family Windows reported.
- The **Local port** heading counts matching sockets, including any with
  unknown owners. **Process** and **Application** count distinct known
  owners among the matching rows.
- **Columns** opens a searchable panel for fields including application,
  executable path and remote hostname. Drag a divider to resize a column
  or double-click to fit. Drag headings to reorder the scrolling columns.
  Right-click a heading to reset widths and order. Table choices apply to
  the current session.

## Follow an owner

Right-click a row and choose **Go to Application** or **Go to process**.
RWPI opens the owner's Network details on **Last refresh**. The menu also
offers copying endpoints, a remote address and the PID, opening the
executable's folder and viewing file properties when available.

The Network detail panel has a scrollable **Connections and ports** table.
It starts with all states for the selected process or all processes in
the selected application. The dropdowns are under **Filter** in this
compact layout. Choose **Ports ↗** to see all of that owner's sockets on
the full page. Click **×** on the owner filter to return to all owners.

**Unknown** retains the PID when RWPI cannot match a running process.
**No owner** means Windows reported PID 0, as can occur in `TIME_WAIT`.
Shared service hosts may be the only owners Windows identifies. A failed
update displays a warning. A successful empty result cannot guarantee a
future bind will succeed. Reservations and short-lived sockets can escape
a snapshot.

## Hostnames and IP information

RWPI keeps the numeric address visible and puts names in **Remote hostname**.
You can search by IP in both tables before, during and after a lookup.
Searching by IP also works with hostname resolution off.

- For one address, right-click a connection and choose **Resolve hostname**.
- For a one-time lookup, click **Resolve hostnames** in the toolbar or
  right-click a connection and choose **Resolve all remote addresses**.
  The batch covers the filtered list at the time you start it, including
  rows off screen. New connections do not join the batch. The button is
  disabled when the list has no remote addresses, as with TCP listeners.
- For ongoing lookups, enable **Columns › Resolve hostnames automatically**.
  This option covers visible rows and is off by default.

Visible addresses go first. Progress counts distinct addresses that need
a lookup, including lookups already in progress. **Cancel** stops queued
work. Up to four Windows lookups per view can finish after cancellation.
Results are cached for five minutes and misses for one minute. Loopback
addresses display as `localhost` without a DNS query.

Windows may send reverse DNS queries to the configured resolver. A reverse
DNS name can differ from the website you visited. **Unknown** means the
lookup returned no name.

For eligible public remote addresses, **IPinfo ↗** opens the selected IP
in your browser. The site receives the address in the URL. Network provider
and location information can be approximate. No automatic lookup uses
IPinfo. Local, private and special-use addresses have no external link.
