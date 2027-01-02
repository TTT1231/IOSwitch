@{
    ModuleVersion        = '1.0'
    PowerShellVersion    = '5.1'
    CompatiblePSEditions = @('Desktop')
    RootModule           = 'IOSwitch.dll'
    # Still the original commands, only passed through so that IOSwitch.dll loads first
    NestedModules        = @('Microsoft.PowerShell.Utility')
    CmdletsToExport      = @('Invoke-RestMethod', 'Invoke-WebRequest', 'New-Object', 'Add-Type', 'Invoke-Expression')
    FunctionsToExport    = @()
    VariablesToExport    = @()
    AliasesToExport      = @()
}
