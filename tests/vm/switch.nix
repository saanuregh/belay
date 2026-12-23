# `belay switch` and `belay build` of the machine itself.
{ vm, ... }: vm.mkLocalTest "switch" ./switch.py
