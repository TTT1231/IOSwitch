#!/bin/sh
# Git Bash 和 Git 用的 ssh、scp、sftp。Git Bash 里直接敲的，参数由旁边的同名 exe 算好，再原地换成真正的程序，
# 终端的输入输出不经过别的进程。关掉路径转换，远端命令里的路径才不会被改写
# Git 用的不原地换：那样 ssh 结束、提示符出来以后，控制台还要几十毫秒才恢复，
# PowerShell 正好在这时接手的话，回车会变成 m。由 exe 等它结束就没有这个空档
if [ "$1" = __git ]; then
    MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' exec "${0%/*}/${0##*/}.exe" "$@"
fi
plan=$(MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' "${0%/*}/${0##*/}.exe" __plan "$@") || exit 255
eval "exec $plan"
