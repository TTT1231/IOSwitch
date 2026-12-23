#!/bin/sh
# Git Bash 和 Git 用的 ssh、scp、sftp。参数由旁边的同名 exe 算好，再原地换成真正的程序，
# 终端的输入输出不经过别的进程。关掉路径转换，远端命令里的路径才不会被改写
plan=$(MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' "${0%/*}/${0##*/}.exe" __plan "$@") || exit 255
eval "exec $plan"
