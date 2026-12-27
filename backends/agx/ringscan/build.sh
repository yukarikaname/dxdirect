#!/bin/sh
set -e
cd "$(dirname "$0")"
clang -fobjc-arc -O2 -w ringscan.m -framework Foundation -framework Metal -o ringscan
