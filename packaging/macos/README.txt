Iris {VERSION}

Double-click "Install Iris.pkg". It puts the iris command in /usr/local/bin
(the program and its web runtime live in /usr/local/lib/iris). It runs on
Apple Silicon and Intel Macs.

The package isn't signed yet. If macOS won't open it, right-click it and
choose Open, or allow it under System Settings > Privacy & Security.

Then, in a new Terminal window:

    iris --version
    iris primer

To uninstall:

    sudo rm -rf /usr/local/lib/iris /usr/local/bin/iris
    sudo pkgutil --forget io.github.gnubyte.iris

https://github.com/gnubyte/iris-lang
