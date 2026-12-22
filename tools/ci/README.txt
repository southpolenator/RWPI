RWPI - Performance Insights for Windows x64

Extract all files to one folder and run rwpi.exe. Keep rwpi-service.exe
beside it. Basic monitoring works without administrator rights.

The optional service runs at Windows startup. Install it from Settings >
Service if you want advanced diagnostics without running the interface as
administrator. Installing the service or replacing Windows Task Manager
affects all users and requires administrator approval.

Before deleting this folder, undo any optional changes you made.
- If you replaced Task Manager, choose Settings > System > Windows Task
  Manager > Restore Task Manager.
- If you installed the service, choose Settings > Service > Remove.
Close RWPI, then delete the folder. Preferences are kept in %APPDATA%\RWPI.

Documentation and source code
https://github.com/southpolenator/RWPI

RWPI is licensed under the Apache License 2.0. See LICENSE.
