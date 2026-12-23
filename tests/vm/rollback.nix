# `belay rollback` and `belay status` of the machine itself.
{ vm, ... }: vm.mkLocalTest "rollback" ./rollback.py
